//! Where the window stands with its Server, and the whole-window states it draws where there is no Server to draw
//! from: the band, and the state alone.
//!
//! These are the desktop's own, over `shaman-managed-client`, since they stand before any model exists. The first
//! two are here: starting, and a start that failed. Stopped, another release and a path that does not last are cases
//! of [`WholeWindow`] still to come.

use std::time::Duration;

use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Collapsible, Kit};
use shaman_managed_client::{ConnectStage, ManagedEvent, StartupFailure};

use crate::start::{Cause, StartEvent, StartFailure, StartRequest};
use crate::window::Window;

/// What a start that failed says first.
pub(crate) const START_FAILED: &str = "Shaman couldn't start its server";

/// What the window says once a start has run for longer than [`Timings::quiet_start`].
pub(crate) const STARTING: &str = "Starting Shaman…";

/// The script that builds the app and the `shaman` beside it, which a development build's failures name.
const DEVELOPMENT_SCRIPT: &str = "scripts/desktop-dev.sh";

/// What the disclosure holding what the start said and the log's tail is called.
const DETAILS: &str = "Details";

/// What the log's place in the copied details is called.
const LOG: &str = "Server log";

/// What the disclosure says where the server has written no log.
const NO_LOG: &str = "The server hasn't written a log.";

/// The widest a failure's text runs, in points.
const FAILURE_WIDTH: f32 = 560.0;

/// How long the window waits on, each injectable so a test passes it as the `dt` of its frames.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timings {
    /// How long a start draws nothing but the band before saying it is starting, since attaching to a running
    /// Server takes milliseconds.
    pub(crate) quiet_start: Duration,
}

impl Default for Timings {
    fn default() -> Timings {
        Timings {
            quiet_start: Duration::from_millis(500),
        }
    }
}

/// Where the window stands with its Server.
pub(crate) enum ServerStanding {
    /// There is no Server to draw from: the window holds its band and this state, and nothing else.
    WholeWindow(WholeWindow),
    /// The Server has answered and its Settings have arrived, so the panes take the window.
    Attached,
}

/// A state the whole window stands in while there is no Server to draw from.
pub(crate) enum WholeWindow {
    Starting(Starting),
    StartFailed(StartFailed),
}

/// A start under way.
#[derive(Debug, Default)]
pub(crate) struct Starting {
    /// How far the connect has come, as `shaman-managed-client` reports it.
    pub(crate) stage: Option<ConnectStage>,
    /// When the start was first polled, on the app's clock.
    since: Option<f64>,
    /// Whether the start has run past its quiet half second, and says so.
    pub(crate) shown: bool,
    /// Whether the Server has answered.
    answered: bool,
    /// Whether its Settings have arrived.
    settings_arrived: bool,
}

impl Starting {
    /// A start that has run past its quiet time.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn shown() -> Starting {
        Starting {
            shown: true,
            ..Starting::default()
        }
    }
}

/// A start that failed, which stays so until a reader asks for another.
#[derive(Debug)]
pub(crate) struct StartFailed {
    pub(crate) failure: StartFailure,
    /// Whether the disclosure holding the log's tail is open.
    pub(crate) log_open: bool,
}

impl ServerStanding {
    /// Where a window stands as it opens: starting.
    pub(crate) fn opening() -> ServerStanding {
        ServerStanding::WholeWindow(WholeWindow::Starting(Starting::default()))
    }
}

impl Window {
    /// Lands what the process's start said: the one function every start event reaches the window through, from
    /// `AppHandle::update` in the executable and directly in a test.
    pub(crate) fn land(&mut self, tx: &mut Tx, event: StartEvent) {
        // The Settings are taken however the window stands, since they change after it has attached too.
        if let StartEvent::Server(event) = &event
            && let ManagedEvent::SettingsSnapshot(snapshot) = &**event
        {
            self.take_settings(tx, snapshot);
        }
        let ServerStanding::WholeWindow(WholeWindow::Starting(starting)) = &mut self.server else {
            // Once attached, what the Server says belongs to the model; and a failure stands until "Try again".
            return;
        };
        match event {
            StartEvent::Stage(stage) => starting.stage = Some(stage),
            StartEvent::Failed(failure) => {
                self.server = ServerStanding::WholeWindow(WholeWindow::StartFailed(StartFailed {
                    failure,
                    log_open: false,
                }));
                return;
            }
            StartEvent::Server(event) => match *event {
                ManagedEvent::Connected(_) => starting.answered = true,
                ManagedEvent::SettingsSnapshot(_) => starting.settings_arrived = true,
                _ => {}
            },
        }
        if starting.answered && starting.settings_arrived {
            self.server = ServerStanding::Attached;
        }
    }

    /// Asks the process's start for a fresh start, and stands starting again.
    fn try_again(&mut self) {
        self.start.ask(StartRequest::Start);
        self.server = ServerStanding::opening();
    }

    fn start_failed(&mut self) -> Option<&mut StartFailed> {
        match &mut self.server {
            ServerStanding::WholeWindow(WholeWindow::StartFailed(failed)) => Some(failed),
            _ => None,
        }
    }
}

/// Moves a start past its quiet time once it has run that long, on the clock Rune polls with; true when that changed
/// what the window draws.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let quiet = window.timings.quiet_start.as_secs_f64();
    let ServerStanding::WholeWindow(WholeWindow::Starting(starting)) = &mut window.server else {
        return false;
    };
    if starting.shown {
        return false;
    }
    let since = *starting.since.get_or_insert(clock);
    let waited = clock - since;
    if waited >= quiet {
        starting.shown = true;
        return true;
    }
    tx.wake_after(Duration::from_secs_f64(quiet - waited));
    false
}

/// Draws `state`, which stands for the whole window beneath the band.
pub(crate) fn view(window: &Window, state: &WholeWindow, kit: &Kit) -> El {
    let mut whole = col()
        .key("whole-window")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .center()
        .gap(12.0)
        .padding(24.0);
    match state {
        WholeWindow::Starting(starting) => {
            // Nothing at all for the quiet time, not even the Channel.
            if !starting.shown {
                return whole;
            }
            whole = whole.child(
                text(starting_line(starting.stage))
                    .key("starting")
                    .font(kit.ty.body)
                    .color(kit.c.text_muted),
            );
        }
        WholeWindow::StartFailed(failed) => whole = whole.child(failure(window, failed, kit)),
    }
    // Any Channel but the release one is named in every whole-window state.
    if !window.channel.is_release() {
        whole = whole.child(
            text(window.channel.as_str().to_owned())
                .key("channel")
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    }
    whole
}

/// What the starting state says at `stage`. Every stage of a connect says the same; reading the shell's environment,
/// a stage still to come, will say otherwise.
fn starting_line(stage: Option<ConnectStage>) -> &'static str {
    match stage {
        None | Some(ConnectStage::Finding | ConnectStage::Starting | ConnectStage::Attaching) => {
            STARTING
        }
    }
}

fn failure(window: &Window, failed: &StartFailed, kit: &Kit) -> El {
    let cause = cause(&failed.failure.cause, window.development);
    let mut content = col()
        .key("start-failed")
        .w_full()
        .max_w(FAILURE_WIDTH)
        .min_w(0.0)
        .gap(12.0)
        // A failure's text can be selected and copied, all of it at once.
        .selection_group(true)
        .child(
            text(START_FAILED)
                .key("failure-title")
                .font(kit.ty.body_medium)
                .color(kit.c.text_base)
                .selectable(true),
        )
        .child(
            text(cause)
                .key("failure-cause")
                .font(kit.ty.body)
                .color(kit.c.text_muted)
                .wrap()
                .selectable(true),
        );
    let mono = |said: String, key: &str| {
        text(said)
            .key(key)
            .font(kit.ty.mono)
            .color(kit.c.text_muted)
            .wrap()
            .selectable(true)
    };
    let mut disclosure = Collapsible::new(DETAILS, failed.log_open)
        .arrow_always()
        .on_toggle(|w: &mut Window| {
            if let Some(failed) = w.start_failed() {
                failed.log_open = !failed.log_open;
            }
        });
    if let Some(looked) = looked_for(&failed.failure.cause) {
        disclosure = disclosure.child(mono(looked, "failure-looked"));
    }
    if let Some(error) = &failed.failure.error {
        disclosure = disclosure.child(mono(error.clone(), "failure-error"));
    }
    let tail = failed.failure.log_tail.clone();
    disclosure = disclosure.child(mono(
        tail.unwrap_or_else(|| NO_LOG.to_owned()),
        "failure-log",
    ));
    content = content.child(disclosure.build(kit).key("details"));
    let mut actions = row().key("failure-actions").gap(8.0);
    if offers_try_again(&failed.failure.cause) {
        actions = actions.child(
            Button::new("Try again")
                .variant(ButtonVariant::Contrast)
                .on_press(Window::try_again)
                .build(kit)
                .key("try-again"),
        );
    }
    if failed.failure.log.is_some() {
        actions = actions.child(
            Button::new("Show log")
                .on_press_tx(|w: &mut Window, tx: &mut Tx| {
                    let Some(log) = w.start_failed().and_then(|f| f.failure.log.clone()) else {
                        return;
                    };
                    w.services.files.reveal(tx, &log);
                })
                .build(kit)
                .key("show-log"),
        );
    }
    actions = actions.child(
        Button::new("Copy details")
            .on_press_tx(|w: &mut Window, tx: &mut Tx| {
                let development = w.development;
                let Some(details) = w.start_failed().map(|f| details(&f.failure, development))
                else {
                    return;
                };
                w.services.clipboard.copy(tx, details);
            })
            .build(kit)
            .key("copy-details"),
    );
    content.child(actions)
}

/// Whether a start that failed for `cause` may be tried again as it stands. One whose app and `shaman` speak
/// different wires never comes good by trying again: it takes building, or installing, both together.
fn offers_try_again(cause: &Cause) -> bool {
    !matches!(cause, Cause::Startup(StartupFailure::WireDiffers))
}

/// The one plain sentence a start that failed for `cause` gives for it, in the window's own words whatever the start
/// said. A development build names the script that builds the app and its `shaman` together, where building is what
/// the cause wants.
pub(crate) fn cause(cause: &Cause, development: bool) -> String {
    match cause {
        Cause::Missing { .. } if development => {
            format!("No shaman was built beside this app: build both with {DEVELOPMENT_SCRIPT}.")
        }
        Cause::Missing { .. } => {
            "The shaman this app carries is missing: install Shaman again.".to_owned()
        }
        Cause::Startup(StartupFailure::WireDiffers) if development => format!(
            "This app and the shaman beside it were built from different source: build both together with \
             {DEVELOPMENT_SCRIPT}."
        ),
        Cause::Startup(StartupFailure::WireDiffers) => {
            "This app and the shaman it carries don't match: install Shaman again.".to_owned()
        }
        Cause::Startup(StartupFailure::Unidentified) => {
            "The shaman this app carries couldn't be read.".to_owned()
        }
        Cause::Startup(StartupFailure::Unlaunchable) => {
            "The shaman this app carries couldn't be run.".to_owned()
        }
        Cause::Startup(StartupFailure::Exited) => {
            "The server stopped before it was ready.".to_owned()
        }
        Cause::Startup(StartupFailure::TimedOut) => "The server wasn't ready in time.".to_owned(),
        Cause::Startup(StartupFailure::ReportedFailed) => {
            "The server reported that it couldn't start.".to_owned()
        }
        Cause::Startup(StartupFailure::StreamsDidNotOpen) => {
            "The server started but didn't let this app attach.".to_owned()
        }
        Cause::Unconfigured => "Shaman couldn't work out how to start its server here.".to_owned(),
        Cause::Stopped => "The server was stopped while Shaman was starting it.".to_owned(),
        Cause::Lost => "The server stopped answering before it was ready.".to_owned(),
        Cause::Unexplained => "Something unexpected stopped it: the details say what.".to_owned(),
    }
}

/// Where the app looked for a `shaman` it did not find there, for whoever has to put one there.
fn looked_for(cause: &Cause) -> Option<String> {
    match cause {
        Cause::Missing { carried } => Some(format!(
            "The app looks for its shaman at {}.",
            carried.display()
        )),
        _ => None,
    }
}

/// What "Copy details" copies: what the window says, where the app looked for a `shaman` it did not find, where the
/// log is, what the start said where the window has no words of its own for it, and the log's tail.
fn details(failure: &StartFailure, development: bool) -> String {
    let mut details = format!("{START_FAILED}\n{}\n", cause(&failure.cause, development));
    if let Some(looked) = looked_for(&failure.cause) {
        details.push_str(&format!("{looked}\n"));
    }
    if let Some(log) = &failure.log {
        details.push_str(&format!("{LOG}: {}\n", log.display()));
    }
    if let Some(error) = &failure.error {
        details.push_str(&format!("\n{error}\n"));
    }
    match &failure.log_tail {
        Some(tail) => details.push_str(&format!("\n{tail}\n")),
        None => details.push_str(&format!("\n{NO_LOG}\n")),
    }
    details
}

#[cfg(test)]
mod tests {
    use rune::{ElementInfo, Env, Runtime};
    use shaman_managed_client::channel::Channel;
    use shaman_protocol::{Health, LifecycleState, ServerIdentity, SettingsSnapshot};

    use shaman_managed_client::ManagedClientConfig;

    use super::*;
    use crate::os::{Recorded, Services};
    use crate::scenes::{self, start_failure};
    use crate::start::{ReceivedRequests, StartRequests};
    use crate::window::app;

    /// A window as it opens, drawn headless, with what it asks of the start and of the OS.
    struct Opened {
        rt: Runtime<Window>,
        requests: ReceivedRequests,
        recorded: Recorded,
    }

    fn opened_on(channel: &str) -> Opened {
        let (start, requests) = StartRequests::channel();
        let (services, recorded) = Services::recording();
        let window = Window::opening(Channel::new(channel).unwrap(), start, services);
        let size = window.size;
        let mut rt = app(window).headless_runtime(size, Env::new(false, 2.0));
        rt.frame(0.0);
        Opened {
            rt,
            requests,
            recorded,
        }
    }

    fn opened() -> Opened {
        opened_on("debug")
    }

    /// The element keyed `key` that the window draws, and not one leaving it.
    fn find(rt: &Runtime<Window>, key: &str) -> Option<ElementInfo> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
    }

    fn text_of(rt: &Runtime<Window>, key: &str) -> String {
        find(rt, key)
            .unwrap_or_else(|| panic!("no element keyed {key:?}"))
            .text
            .unwrap_or_else(|| panic!("{key:?} holds no text"))
    }

    fn press(rt: &mut Runtime<Window>, key: &str) {
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("nothing to press keyed {key:?}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    }

    fn land(rt: &mut Runtime<Window>, event: StartEvent) {
        rt.update(move |window, tx| window.land(tx, event));
        rt.frame(0.0);
    }

    fn server(event: ManagedEvent) -> StartEvent {
        StartEvent::Server(Box::new(event))
    }

    fn answered() -> StartEvent {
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

    fn failed(cause: Cause) -> StartEvent {
        StartEvent::Failed(start_failure(cause))
    }

    fn exited() -> Cause {
        Cause::Startup(StartupFailure::Exited)
    }

    fn wire_differs() -> Cause {
        Cause::Startup(StartupFailure::WireDiffers)
    }

    fn starting(rt: &Runtime<Window>) -> &Starting {
        match &rt.state.server {
            ServerStanding::WholeWindow(WholeWindow::Starting(starting)) => starting,
            _ => panic!("the window is not starting"),
        }
    }

    #[test]
    fn for_its_first_half_second_a_start_draws_the_band_alone() {
        let Opened { mut rt, .. } = opened();
        for _ in 0..2 {
            assert!(find(&rt, "band").is_some());
            assert!(find(&rt, "whole-window").is_some());
            for key in ["starting", "channel", "main"] {
                assert!(find(&rt, key).is_none(), "{key} is drawn");
            }
            rt.frame(0.249);
        }
        rt.frame(0.002);
        assert_eq!(text_of(&rt, "starting"), "Starting Shaman…");
        assert_eq!(text_of(&rt, "channel"), "debug");
        assert!(find(&rt, "main").is_none(), "the panes wait for the Server");
    }

    #[test]
    fn the_quiet_time_is_injectable() {
        let Opened { mut rt, .. } = opened();
        rt.state.timings.quiet_start = Duration::from_secs(3);
        rt.frame(2.9);
        assert!(find(&rt, "starting").is_none());
        rt.frame(0.2);
        assert_eq!(text_of(&rt, "starting"), STARTING);
    }

    #[test]
    fn the_starting_state_reads_the_stages_of_a_connect() {
        let Opened { mut rt, .. } = opened();
        assert_eq!(starting(&rt).stage, None);
        for stage in [
            ConnectStage::Finding,
            ConnectStage::Starting,
            ConnectStage::Attaching,
        ] {
            land(&mut rt, StartEvent::Stage(stage));
            assert_eq!(starting(&rt).stage, Some(stage));
        }
        rt.frame(1.0);
        assert_eq!(text_of(&rt, "starting"), STARTING);
    }

    #[test]
    fn the_panes_take_the_window_once_the_server_has_answered_and_its_settings_arrived() {
        let Opened { mut rt, .. } = opened();
        rt.frame(1.0);
        land(&mut rt, answered());
        assert!(
            find(&rt, "main").is_none(),
            "an answer without Settings is not enough"
        );
        assert_eq!(text_of(&rt, "starting"), STARTING);
        land(
            &mut rt,
            server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
        );
        assert!(find(&rt, "main").is_some());
        assert!(find(&rt, "whole-window").is_none());
    }

    #[test]
    fn a_start_that_fails_says_so_with_its_cause_and_what_to_do() {
        let Opened { mut rt, .. } = opened();
        land(&mut rt, failed(exited()));
        assert_eq!(text_of(&rt, "failure-title"), START_FAILED);
        assert_eq!(
            text_of(&rt, "failure-cause"),
            "The server stopped before it was ready."
        );
        for (key, label) in [
            ("try-again", "Try again"),
            ("show-log", "Show log"),
            ("copy-details", "Copy details"),
        ] {
            let button = find(&rt, key).unwrap_or_else(|| panic!("no {label}"));
            assert_eq!(button.role, "button", "{label}");
            assert_eq!(button.label.as_deref(), Some(label));
        }
        assert_eq!(text_of(&rt, "channel"), "debug");
        assert!(find(&rt, "main").is_none());
    }

    #[test]
    fn the_logs_tail_is_held_in_a_disclosure() {
        let Opened { mut rt, .. } = opened();
        land(&mut rt, failed(exited()));
        assert!(find(&rt, "failure-log").is_none(), "it opens closed");
        press(&mut rt, "details/trigger");
        assert_eq!(
            text_of(&rt, "failure-log"),
            start_failure(exited()).log_tail.unwrap()
        );
        assert!(
            find(&rt, "failure-error").is_none(),
            "a cause the window says in its own words keeps none of the start's"
        );
        press(&mut rt, "details/trigger");
        assert!(find(&rt, "failure-log").is_none());
    }

    #[test]
    fn show_log_is_offered_only_where_there_is_a_log() {
        let Opened { mut rt, .. } = opened();
        let failure = StartFailure {
            log: None,
            log_tail: None,
            ..start_failure(exited())
        };
        land(&mut rt, StartEvent::Failed(failure));
        assert!(find(&rt, "show-log").is_none());
        press(&mut rt, "details/trigger");
        assert_eq!(text_of(&rt, "failure-log"), NO_LOG);
    }

    #[test]
    fn nothing_retries_a_start_that_failed_by_itself() {
        let Opened {
            mut rt,
            mut requests,
            ..
        } = opened();
        land(&mut rt, failed(exited()));
        for _ in 0..10 {
            rt.frame(60.0);
        }
        assert_eq!(requests.try_next(), None);
        assert!(find(&rt, "failure-title").is_some());
    }

    #[test]
    fn try_again_asks_for_a_fresh_start_and_stands_starting() {
        let Opened {
            mut rt,
            mut requests,
            ..
        } = opened();
        land(&mut rt, failed(exited()));
        press(&mut rt, "try-again");
        assert_eq!(requests.try_next(), Some(StartRequest::Start));
        assert_eq!(requests.try_next(), None);
        assert!(find(&rt, "failure-title").is_none());
        assert!(find(&rt, "starting").is_none(), "quiet again at first");
        rt.frame(0.5);
        assert_eq!(text_of(&rt, "starting"), STARTING);
    }

    #[test]
    fn show_log_reveals_the_log_and_copy_details_copies_what_the_start_said() {
        let Opened {
            mut rt, recorded, ..
        } = opened();
        let failure = start_failure(exited());
        land(&mut rt, StartEvent::Failed(failure.clone()));
        press(&mut rt, "show-log");
        assert_eq!(*recorded.revealed.borrow(), [failure.log.clone().unwrap()]);
        assert!(recorded.copied.borrow().is_empty());
        press(&mut rt, "copy-details");
        let copied = recorded.copied.borrow();
        let [copied] = copied.as_slice() else {
            panic!("copied {copied:?}");
        };
        for said in [
            START_FAILED,
            "The server stopped before it was ready.",
            &failure.log.unwrap().display().to_string(),
            &failure.log_tail.unwrap(),
        ] {
            assert!(copied.contains(said), "{said:?} is not in {copied:?}");
        }
    }

    #[test]
    fn what_is_copied_of_a_wire_that_differs_names_no_version() {
        // The failure as the app makes it of the launcher's, whose words name both wires' numbers.
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858").unwrap();
        let launcher = shaman_managed_client::StartupError::standing_in(
            StartupFailure::WireDiffers,
            "registered Shaman server protocol version 120 is incompatible with client protocol \
             version 121. Inspect \"server.log\" and retry.",
        );
        let failure = StartFailure::of_connect(&anyhow::Error::new(launcher), &client);
        let Opened {
            mut rt, recorded, ..
        } = opened();
        land(&mut rt, StartEvent::Failed(failure));
        press(&mut rt, "copy-details");
        press(&mut rt, "details/trigger");
        let copied = recorded.copied.borrow();
        assert!(!copied[0].to_lowercase().contains("version"), "{copied:?}");
        assert!(find(&rt, "failure-error").is_none());
    }

    #[test]
    fn a_failure_the_window_has_no_words_for_is_said_plainly_and_kept_for_the_details() {
        let state = tempfile::tempdir().unwrap();
        let error = ManagedClientConfig::new(state.path(), "not a channel")
            .expect_err("a channel shaman refuses");
        let client = ManagedClientConfig::new(state.path(), "issue-858").unwrap();
        let failure = StartFailure::of_connect(&error, &client);
        let said = format!("{error:#}");
        let Opened {
            mut rt, recorded, ..
        } = opened();
        land(&mut rt, StartEvent::Failed(failure));
        let cause = text_of(&rt, "failure-cause");
        assert_eq!(
            cause,
            "Something unexpected stopped it: the details say what."
        );
        assert!(find(&rt, "try-again").is_some());
        press(&mut rt, "details/trigger");
        assert_eq!(text_of(&rt, "failure-error"), said);
        press(&mut rt, "copy-details");
        assert!(recorded.copied.borrow()[0].contains(&said));
    }

    #[test]
    fn in_development_a_wire_that_differs_says_to_build_both_together_and_offers_no_try_again() {
        let Opened { mut rt, .. } = opened();
        rt.update(|window, _| window.development = true);
        land(&mut rt, failed(wire_differs()));
        let cause = text_of(&rt, "failure-cause");
        assert!(
            cause.contains("build both together with scripts/desktop-dev.sh"),
            "{cause}"
        );
        assert!(find(&rt, "try-again").is_none());
        assert!(find(&rt, "show-log").is_some());
        assert!(find(&rt, "copy-details").is_some());
    }

    #[test]
    fn a_missing_carried_shaman_names_what_to_build_in_development() {
        let missing = Cause::Missing {
            carried: "shaman".into(),
        };
        assert_eq!(
            cause(&missing, true),
            "No shaman was built beside this app: build both with scripts/desktop-dev.sh."
        );
        assert!(!cause(&missing, false).contains("scripts/"));
        let Opened {
            mut rt, recorded, ..
        } = opened();
        land(&mut rt, failed(missing));
        assert!(
            find(&rt, "try-again").is_some(),
            "once built, it may be tried again"
        );
        let looked = "The app looks for its shaman at shaman.";
        press(&mut rt, "details/trigger");
        assert_eq!(text_of(&rt, "failure-looked"), looked);
        press(&mut rt, "copy-details");
        assert!(recorded.copied.borrow()[0].contains(looked));
    }

    #[test]
    fn no_cause_says_version_or_capitalises_a_domain_term() {
        // Real failures, each as the start meets it: what they say stays out of the sentence.
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858").unwrap();
        let stopped = anyhow::Error::new(shaman_managed_client::StoppedDuringLaunch {
            instance_id: uuid::Uuid::nil(),
        });
        let refused = ManagedClientConfig::new(state.path(), "not a channel")
            .err()
            .unwrap();
        let unreadable = "neither"
            .parse::<shaman_managed_client::channel::IdentityStoreChoice>()
            .err()
            .unwrap()
            .context("read SHAMAN_IDENTITY_STORE");
        let met = [
            StartFailure::of_connect(&stopped, &client),
            StartFailure::of_connect(&refused, &client),
            StartFailure::unconfigured(&unreadable),
        ];
        assert_eq!(
            met.each_ref().map(|failure| failure.cause.clone()),
            [Cause::Stopped, Cause::Unexplained, Cause::Unconfigured]
        );
        for failure in &met {
            let said = cause(&failure.cause, true);
            let raw = failure.error.clone().unwrap_or_else(|| stopped.to_string());
            assert!(!said.contains(&raw), "{said}");
        }
        let mut causes = vec![
            Cause::Missing {
                carried: "shaman".into(),
            },
            wire_differs(),
            Cause::Lost,
        ];
        causes.extend(met.map(|failure| failure.cause));
        causes.extend(
            [
                StartupFailure::Unidentified,
                StartupFailure::Unlaunchable,
                StartupFailure::Exited,
                StartupFailure::TimedOut,
                StartupFailure::ReportedFailed,
                StartupFailure::StreamsDidNotOpen,
            ]
            .map(Cause::Startup),
        );
        for said in causes
            .iter()
            .flat_map(|c| [cause(c, true), cause(c, false)])
            .chain([START_FAILED.to_owned(), STARTING.to_owned()])
        {
            assert!(!said.to_lowercase().contains("version"), "{said}");
            for term in ["Server", "Channel", "Client"] {
                assert!(!said.contains(term), "{said}");
            }
            assert!(said.ends_with(['.', '…']) || said == START_FAILED, "{said}");
        }
    }

    #[test]
    fn a_failures_text_can_be_selected_and_copied() {
        let Opened { mut rt, .. } = opened();
        land(&mut rt, failed(exited()));
        rt.update(|_, tx| tx.select_all_text("start-failed"));
        rt.frame(0.0);
        let selected = rt.selected_text().unwrap_or_default();
        assert!(selected.contains(START_FAILED), "{selected:?}");
        assert!(
            selected.contains("The server stopped before it was ready."),
            "{selected:?}"
        );
    }

    #[test]
    fn the_release_channel_is_named_in_no_whole_window_state() {
        let Opened { mut rt, .. } = opened_on(Channel::RELEASE);
        rt.frame(1.0);
        assert!(find(&rt, "starting").is_some());
        assert!(find(&rt, "channel").is_none());
        land(&mut rt, failed(exited()));
        assert!(find(&rt, "channel").is_none());
    }

    #[test]
    fn a_failure_after_the_window_has_attached_changes_nothing() {
        let Opened { mut rt, .. } = opened();
        land(&mut rt, answered());
        land(
            &mut rt,
            server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
        );
        land(&mut rt, failed(exited()));
        assert!(find(&rt, "main").is_some());
    }

    #[test]
    fn each_state_and_its_words_is_a_scene() {
        let drawn = |name: &str| {
            let Opened { mut rt, .. } = opened();
            let scene = scenes::scene(name);
            rt.update(move |window, _| scene(window));
            rt.frame(0.0);
            rt
        };
        let rt = drawn("opening");
        assert!(find(&rt, "whole-window").is_some());
        assert!(find(&rt, "starting").is_none());
        assert_eq!(text_of(&drawn("starting"), "starting"), STARTING);
        let rt = drawn("start-failed");
        assert_eq!(text_of(&rt, "failure-title"), START_FAILED);
        assert!(find(&rt, "failure-log").is_none());
        assert!(find(&drawn("start-failed-log"), "failure-log").is_some());
        assert!(
            text_of(&drawn("start-failed-missing"), "failure-cause")
                .contains("scripts/desktop-dev.sh")
        );
        let rt = drawn("start-failed-wire");
        assert!(text_of(&rt, "failure-cause").contains("build both together"));
        assert!(find(&rt, "try-again").is_none());
    }
}
