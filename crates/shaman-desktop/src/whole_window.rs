//! Where the window stands with its Server, and the whole-window states it draws where there is no Server to draw
//! from: the band, and the state alone.
//!
//! These are the desktop's own, over `shaman-managed-client`, since they stand where the window has no Server for its
//! model to draw from: starting, a start that failed (or a run that ended once attached), stopped after a Manual stop,
//! another release, and a path that does not last. Only a state's own
//! buttons answer. Its main button holds the keys as it stands: it is the window's default button, which Return
//! presses wherever focus is, as AppKit's is, and it has focus, so Space presses it too and Tab goes on to the rest.

use std::time::Duration;

use rune::{El, Span, Tx, col, rich, row, text};
use rune_kit::{Button, ButtonVariant, Collapsible, Kit};
use shaman_managed_client::{AnotherRelease, ConnectStage, StartupFailure};

use crate::lasting::DoesNotLast;
use crate::platform::Platform;
use crate::run::{Attaching, lifecycle_of};
use crate::start::{Cause, StartEvent, StartFailure, StartRequest};
use crate::window::Window;

/// What a start that failed says first.
pub(crate) const START_FAILED: &str = "Shaman couldn't start its server";

/// What a run that ended once attached says first: the server started, and what was lost is the app's hold on it.
pub(crate) const RUN_ENDED: &str = "Shaman lost its connection to its server";

/// What a run that ended as its open Session's stream could not be read says first: the server is there, and what
/// failed is that one Session.
pub(crate) const SESSION_UNREADABLE: &str = "Shaman couldn't go on reading this session";

/// What a failure says first, by its cause.
fn failure_title(cause: &Cause) -> &'static str {
    match cause {
        Cause::Ended => RUN_ENDED,
        Cause::SessionUnreadable => SESSION_UNREADABLE,
        _ => START_FAILED,
    }
}

/// What the window says once a start has run for longer than [`Timings::quiet_start`].
pub(crate) const STARTING: &str = "Starting Shaman…";

/// What the window says once reading the shell's environment has run for longer than
/// [`Timings::reading_environment`].
pub(crate) const READING_ENVIRONMENT: &str = "Reading your shell's environment…";

/// What the window says after a Manual stop, and what it offers.
pub(crate) const STOPPED: &str = "Shaman's server was stopped";
pub(crate) const STOPPED_SAYS: &str = "Sessions are kept. Start the server to carry on.";

/// What a Mac says where the app runs from a disk image or a temporary place.
pub(crate) const MOVE_TO_APPLICATIONS: &str = "Move Shaman to your Applications folder";
pub(crate) const MOVE_TO_APPLICATIONS_SAYS: &str = "Shaman is running from a disk image or a temporary place. \
                                                     Move it to Applications and open it from there.";

/// What Windows and Linux say where the app runs from a temporary folder, which [`does_not_last_words`] names.
pub(crate) const MOVE_OUT_OF_TEMPORARY: &str = "Move Shaman out of the temporary folder";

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
    /// How long reading the shell's environment runs before the starting state names it.
    pub(crate) reading_environment: Duration,
    /// How often live work on show is drawn again so the durations it counts move: a Sidebar listing live work, and at
    /// most as long before the open Session's Working Indicator wakes to tick its elapsed time.
    pub(crate) live_work_tick: Duration,
    /// How long a self-presented Intervention ignores keys and taps before arming.
    pub(crate) intervention_arming: Duration,
    /// How long the window, quitting for the build Shaman was updated to, waits before saying it is still open and
    /// offering "Quit": longer than an apply's helper waits on it altogether, so the helper has given up on it.
    pub(crate) update_quit_fallback: Duration,
    /// How long a Markdown block's copy button stays in its "Copied" confirmation state before reverting.
    pub(crate) markdown_copy_feedback: Duration,
    /// How often an open network map passively refreshes local loopback diagnostics (zero peer dials or discovery).
    pub(crate) network_map_refresh: Duration,
    /// Elapsed time without local connectivity stream progress (snapshot, update, or 10 s heartbeat) before
    /// live connection observations are marked temporarily stale and a fresh snapshot is requested (`#1280`).
    pub(crate) network_map_stream_stale: Duration,
    /// How long a newly promoted connection's handoff emphasis banner stays visible before expiring (`#1284`).
    pub(crate) network_map_handoff_emphasis: Duration,
}

impl Default for Timings {
    fn default() -> Timings {
        Timings {
            quiet_start: Duration::from_millis(500),
            reading_environment: Duration::from_millis(1500),
            live_work_tick: Duration::from_secs(1),
            intervention_arming: shaman_client_model::approval::INTERVENTION_ARMING_DELAY,
            update_quit_fallback: shaman_protocol::update::DESKTOP_WAIT + Duration::from_secs(2),
            markdown_copy_feedback: Duration::from_secs(2),
            network_map_refresh: shaman_protocol::DEFAULT_LOCAL_PERFORMANCE_SAMPLE_INTERVAL,
            network_map_stream_stale: shaman_protocol::DEFAULT_LOCAL_STREAM_STALE_AFTER,
            network_map_handoff_emphasis: Duration::from_millis(1200),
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
    /// The Channel's Server was stopped by its user, while the app was starting it, recovering it or attached to it.
    /// Nothing starts by itself: "Start server" is a launch made after the stop.
    Stopped,
    /// A `shaman` of another release serves the Channel on a wire the app does not speak, which the app never
    /// replaces: "Quit" alone, and which side to update.
    AnotherRelease(AnotherRelease),
    /// The app runs from a path that does not last, and does nothing at all there: "Quit" alone.
    DoesNotLast(DoesNotLast),
}

impl WholeWindow {
    /// The key of the button that holds the keys as the state stands, where it has one: the one place it is decided,
    /// which the view makes the default button and [`poll`] focuses.
    fn main_button(&self) -> Option<&'static str> {
        match self {
            WholeWindow::Starting(_) => None,
            WholeWindow::StartFailed(failed) => {
                offers_try_again(&failed.failure.cause).then_some("try-again")
            }
            WholeWindow::Stopped => Some("start-server"),
            WholeWindow::AnotherRelease(_) | WholeWindow::DoesNotLast(_) => Some("quit"),
        }
    }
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
    /// When [`ConnectStage::ReadingEnvironment`] was first polled, on the app's clock.
    reading_since: Option<f64>,
    /// Whether reading the shell's environment has run past [`Timings::reading_environment`].
    pub(crate) reading_shown: bool,
    /// How far it has come toward attaching.
    attaching: Attaching,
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

    /// A start whose shell environment read has run past [`Timings::reading_environment`].
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn reading_environment() -> Starting {
        Starting {
            stage: Some(ConnectStage::ReadingEnvironment),
            shown: true,
            reading_shown: true,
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

    /// Whether a start still has the Server to lose, so that a Manual stop, a Server of another release, or a start or
    /// run that fails moves the window: while it starts, and once attached. A state that waits on a reader has no
    /// start under way, and none of those is news to it.
    fn has_a_start(&self) -> bool {
        matches!(
            self,
            ServerStanding::Attached | ServerStanding::WholeWindow(WholeWindow::Starting(_))
        )
    }
}

impl Window {
    /// Lands what the process's start said: the one function every start event reaches the window through, from
    /// `AppHandle::update` in the executable and directly in a test.
    pub(crate) fn land(&mut self, tx: &mut Tx, event: StartEvent) {
        let event = match event {
            StartEvent::Running(replier) => return self.begin_run(replier),
            StartEvent::ServerLog(log) => {
                self.server_log = Some(log);
                self.sync_notices();
                return;
            }
            StartEvent::ShellEnvironment(outcome) => {
                self.land_shell_environment(outcome);
                return;
            }
            StartEvent::RestartStage(stage) => {
                self.land_restart_stage(stage);
                return;
            }
            StartEvent::RestartFailed {
                failure,
                stopped_old_server,
            } => {
                self.land_restart_failed(failure, stopped_old_server);
                return;
            }
            // What the Server says lands in the model however the window stands, and its first answer and Settings
            // attach a window that is starting.
            StartEvent::Handed(handed) => {
                let attaches = match (lifecycle_of(&handed.event), &mut self.server) {
                    (Some(event), ServerStanding::WholeWindow(WholeWindow::Starting(starting))) => {
                        starting.attaching.hear(event);
                        starting.attaching.attached()
                    }
                    _ => false,
                };
                self.answer(tx, *handed);
                if attaches {
                    self.server = ServerStanding::Attached;
                }
                return;
            }
            event => event,
        };
        match event {
            StartEvent::Stopped if self.server.has_a_start() => {
                self.end_run();
                self.server = ServerStanding::WholeWindow(WholeWindow::Stopped);
            }
            // Shaman was updated under the window as it watched the apply, and speaks a wire the window does not: the
            // run is over, and the window quits for the new build as it does for one that speaks its own, its overlay
            // standing over whatever the window stands in until it is gone.
            StartEvent::AnotherRelease(AnotherRelease::Updated)
                if self.server.has_a_start()
                    && self
                        .model
                        .update()
                        .updated_under()
                        .is_some_and(|handoff| handoff.reopens_desktop_app()) =>
            {
                self.end_run();
                self.hand_over_to_update(tx);
            }
            StartEvent::AnotherRelease(release) if self.server.has_a_start() => {
                self.end_run();
                self.server = ServerStanding::WholeWindow(self.another_release(release));
            }
            // A start that failed, or a run that ended once attached, leaves the window with no Server to draw from:
            // either stands until "Try again". One that failed while the window stands in any other state is no news.
            StartEvent::Failed(failure) if self.server.has_a_start() => {
                self.end_run();
                self.server = ServerStanding::WholeWindow(WholeWindow::StartFailed(StartFailed {
                    failure,
                    log_open: false,
                }));
            }
            StartEvent::Stage(stage) => {
                if let ServerStanding::WholeWindow(WholeWindow::Starting(starting)) =
                    &mut self.server
                {
                    let was_reading = starting.stage == Some(ConnectStage::ReadingEnvironment);
                    starting.stage = Some(stage);
                    if (stage == ConnectStage::ReadingEnvironment && !was_reading)
                        || stage != ConnectStage::ReadingEnvironment
                    {
                        starting.reading_since = None;
                        starting.reading_shown = false;
                    }
                    // A start that launches a Server asked for the instance it brings, whose answering tells the
                    // reader of no restart; one that finds a Server running brings one this window did not ask for.
                    if stage == ConnectStage::Starting {
                        self.note_new_instance_asked();
                    }
                }
            }
            StartEvent::Stopped
            | StartEvent::AnotherRelease(_)
            | StartEvent::Failed(_)
            | StartEvent::Running(_)
            | StartEvent::ServerLog(_)
            | StartEvent::ShellEnvironment(_)
            | StartEvent::RestartStage(_)
            | StartEvent::RestartFailed { .. }
            | StartEvent::Handed(_) => {}
        }
    }

    /// What a Server of another release comes to. A development build meets one as it starts only where its `shaman`
    /// is the Server's own build and the app speaks another wire, so the two were built from different source: that is
    /// a start that failed for it, saying to build both together, since no update of either helps.
    fn another_release(&self, release: AnotherRelease) -> WholeWindow {
        let starting = matches!(
            self.server,
            ServerStanding::WholeWindow(WholeWindow::Starting(_))
        );
        if self.development && starting && release == AnotherRelease::Updated {
            return WholeWindow::StartFailed(StartFailed {
                failure: StartFailure::of_another_release(release),
                log_open: false,
            });
        }
        WholeWindow::AnotherRelease(release)
    }

    /// Asks the process's start for a fresh start, and stands starting again: what "Try again" and "Start server"
    /// press, the second a launch made after the stop.
    fn start_again(&mut self) {
        // A run that ended as its open Session could not be read leaves that Session, which would only fail the same
        // way again: the next run begins on the list, from which the reader may open it again.
        if let ServerStanding::WholeWindow(WholeWindow::StartFailed(failed)) = &self.server
            && failed.failure.cause == Cause::SessionUnreadable
        {
            self.leave_session();
        }
        self.notices
            .withdraw_kind(&crate::notice_strip::StripNoticeKind::ShellEnvironment);
        self.start.ask(StartRequest::Start);
        self.server = ServerStanding::opening();
    }

    /// Quits the app, leaving the Server as it stands.
    pub(crate) fn quit(&mut self, tx: &mut Tx) {
        self.services.quit.quit(tx);
    }

    fn start_failed(&mut self) -> Option<&mut StartFailed> {
        match &mut self.server {
            ServerStanding::WholeWindow(WholeWindow::StartFailed(failed)) => Some(failed),
            _ => None,
        }
    }
}

/// Hands the keys to a state's main button as it comes to stand, and moves a start past its quiet time once it has run
/// that long, on the clock Rune polls with; true when that changed what the window draws.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let main = match &window.server {
        ServerStanding::WholeWindow(state) => state.main_button(),
        ServerStanding::Attached => None,
    };
    if main != window.keys_held_by {
        window.keys_held_by = main;
        if let Some(main) = main {
            tx.focus_when_shown(main, false);
        }
    }
    let quiet = window.timings.quiet_start.as_secs_f64();
    let reading_delay = window.timings.reading_environment.as_secs_f64();
    let ServerStanding::WholeWindow(WholeWindow::Starting(starting)) = &mut window.server else {
        return false;
    };
    let mut changed = false;
    let mut wake_in: Option<Duration> = None;
    let mut schedule_wake = |remaining: f64| {
        let remaining = Duration::from_secs_f64(remaining.max(0.0));
        wake_in = Some(match wake_in {
            Some(earlier) => earlier.min(remaining),
            None => remaining,
        });
    };
    if !starting.shown {
        let since = *starting.since.get_or_insert(clock);
        let waited = clock - since;
        if waited >= quiet {
            starting.shown = true;
            changed = true;
        } else {
            schedule_wake(quiet - waited);
        }
    }
    if starting.stage == Some(ConnectStage::ReadingEnvironment) {
        if !starting.reading_shown {
            let since = *starting.reading_since.get_or_insert(clock);
            let waited = clock - since;
            if waited >= reading_delay {
                starting.reading_shown = true;
                changed = true;
            } else {
                schedule_wake(reading_delay - waited);
            }
        }
    } else {
        starting.reading_since = None;
        if starting.reading_shown {
            starting.reading_shown = false;
            changed = true;
        }
    }
    if let Some(delay) = wake_in {
        tx.wake_after(delay);
    }
    changed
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
                text(starting_line(starting))
                    .key("starting")
                    .font(kit.ty.body)
                    .color(kit.c.text_muted),
            );
        }
        WholeWindow::StartFailed(failed) => {
            whole = whole.child(failure(window, failed, state.main_button(), kit));
        }
        WholeWindow::Stopped => {
            let start = Button::new("Start server")
                .variant(ButtonVariant::Contrast)
                .on_press(Window::start_again)
                .build(kit);
            let said = stated("stopped", STOPPED, Some(STOPPED_SAYS), kit);
            let buttons = [("start-server", start), ("quit", quit(kit))];
            whole = whole.child(said.child(actions(state.main_button(), buttons)));
        }
        WholeWindow::AnotherRelease(release) => {
            let said = stated("another-release", release.in_a_window(), None, kit);
            let buttons = [("quit", quit(kit))];
            whole = whole.child(said.child(actions(state.main_button(), buttons)));
        }
        WholeWindow::DoesNotLast(why) => {
            let (title, says) = does_not_last_words(window.platform, why);
            let said = stated("does-not-last", &title, Some(&says), kit);
            let buttons = [("quit", quit(kit))];
            whole = whole.child(said.child(actions(state.main_button(), buttons)));
        }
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

/// A state's words, keyed `key`: its title, in which a span between backticks is code, and what it says beneath.
fn stated(key: &str, title: &str, says: Option<&str>, kit: &Kit) -> El {
    let (title, spans) = prose(title);
    let mut stated = col()
        .key(key)
        .w_full()
        .max_w(FAILURE_WIDTH)
        .min_w(0.0)
        .gap(12.0)
        .child(
            rich(title, spans)
                .key("state-title")
                .font(kit.ty.body_medium)
                .color(kit.c.text_base),
        );
    if let Some(says) = says {
        stated = stated.child(
            text(says.to_owned())
                .key("state-says")
                .font(kit.ty.body)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    stated
}

/// `said` as it reads, its backticks taken out and what they held set in the mono face, as Markdown sets a code span.
pub(crate) fn prose(said: &str) -> (String, Vec<Span>) {
    let mut read = String::with_capacity(said.len());
    let mut spans = Vec::new();
    for (i, part) in said.split('`').enumerate() {
        let start = read.len();
        read.push_str(part);
        // Every second part was between backticks.
        if i % 2 == 1 && !part.is_empty() {
            spans.push(Span::new(start, read.len()).mono());
        }
    }
    (read, spans)
}

/// A state's buttons, each by its key, in the order Tab reaches them: the main one first.
fn actions<const N: usize>(main: Option<&str>, buttons: [(&'static str, El); N]) -> El {
    buttons.into_iter().fold(
        row().key("state-actions").gap(8.0),
        |actions, (key, button)| actions.child(keyed(main, key, button)),
    )
}

/// `button` keyed `key`, and the window's default button, which Return presses, where it is the state's `main` one.
fn keyed(main: Option<&str>, key: &'static str, button: El) -> El {
    let button = button.key(key);
    if main == Some(key) {
        button.default_button()
    } else {
        button
    }
}

fn quit(kit: &Kit) -> El {
    Button::new("Quit").on_press(Window::quit).build(kit)
}

/// What a window laid out for `platform` says where the app runs from a path that does not last, `why`. A disk image
/// is met only on a Mac, so it is said in a Mac's words wherever it is posed; a temporary folder in a Mac's too, which
/// name the disk image or temporary place, and in Windows' and Linux's by the folder it is.
pub(crate) fn does_not_last_words(platform: Platform, why: &DoesNotLast) -> (String, String) {
    match why {
        DoesNotLast::Temporary(folder) if platform != Platform::Mac => (
            MOVE_OUT_OF_TEMPORARY.to_owned(),
            format!(
                "Shaman is running from a temporary folder, {}. Move it to a folder of your own and open it from \
                 there.",
                folder.display()
            ),
        ),
        DoesNotLast::Temporary(_) | DoesNotLast::DiskImage => (
            MOVE_TO_APPLICATIONS.to_owned(),
            MOVE_TO_APPLICATIONS_SAYS.to_owned(),
        ),
    }
}

/// What the starting state says: "Starting Shaman…", becoming "Reading your shell's environment…"
/// once reading the shell's environment has run past [`Timings::reading_environment`].
fn starting_line(starting: &Starting) -> &'static str {
    if starting.stage == Some(ConnectStage::ReadingEnvironment) && starting.reading_shown {
        READING_ENVIRONMENT
    } else {
        STARTING
    }
}

fn failure(window: &Window, failed: &StartFailed, main: Option<&str>, kit: &Kit) -> El {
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
            text(failure_title(&failed.failure.cause))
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
        actions = actions.child(keyed(
            main,
            "try-again",
            Button::new("Try again")
                .variant(ButtonVariant::Contrast)
                .on_press(Window::start_again)
                .build(kit),
        ));
    }
    if failed.failure.log.is_some() {
        actions = actions.child(
            Button::new("Show log")
                .on_press(|w: &mut Window, tx: &mut Tx| {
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
            .on_press(|w: &mut Window, tx: &mut Tx| {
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
    !matches!(
        cause,
        Cause::Startup(StartupFailure::WireDiffers) | Cause::AnotherRelease(_)
    )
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
        // A development build's `shaman` of the Server's build, beside an app that speaks another wire: the two were
        // built from different source.
        Cause::AnotherRelease(AnotherRelease::Updated) if development => format!(
            "This app and the shaman beside it were built from different source: build both together with \
             {DEVELOPMENT_SCRIPT}."
        ),
        Cause::AnotherRelease(release) => release.in_a_window().to_owned(),
        // The connect always says which side to update for this, as another release: it stands for no other case.
        Cause::Startup(StartupFailure::WireDiffers) => {
            self::cause(&Cause::AnotherRelease(AnotherRelease::Updated), development)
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
        Cause::Lost => "The server stopped answering before it was ready.".to_owned(),
        Cause::Ended => "Something unexpected ended it: the details say what.".to_owned(),
        Cause::SessionUnreadable => {
            "Its server sent something this app couldn't read: the details say what. Trying again goes back to your \
             sessions."
                .to_owned()
        }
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
    let mut details = format!(
        "{}\n{}\n",
        failure_title(&failure.cause),
        cause(&failure.cause, development)
    );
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
    use rune::Runtime;
    use shaman_managed_client::ManagedClientConfig;
    use shaman_managed_client::ManagedEvent;
    use shaman_managed_client::channel::Channel;
    use shaman_protocol::SettingsSnapshot;

    use super::*;
    use crate::scenes::start_failure;
    use crate::testing::{
        Opened, Opening, RELEASES, answered, element, find, land, opened, pose, press, running_as,
        server, text_of,
    };

    fn opened_on(channel: &'static str) -> Opened {
        Opening::new().on(channel).open()
    }

    fn failed(cause: Cause) -> StartEvent {
        StartEvent::Failed(start_failure(cause))
    }

    fn exited() -> Cause {
        Cause::Startup(StartupFailure::Exited)
    }

    /// How a development build's start that met a `shaman` built apart from it fails.
    fn wire_differs() -> Cause {
        Cause::AnotherRelease(AnotherRelease::Updated)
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
            ConnectStage::ReadingEnvironment,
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
    fn reading_environment_names_the_read_once_it_has_run_one_and_a_half_seconds() {
        let Opened { mut rt, .. } = opened();
        land(&mut rt, StartEvent::Stage(ConnectStage::Finding));
        rt.frame(0.2);
        land(&mut rt, StartEvent::Stage(ConnectStage::ReadingEnvironment));
        // Past the 0.5s quiet start, still under 1.5s of shell reading.
        rt.frame(0.4);
        assert_eq!(text_of(&rt, "starting"), STARTING);
        // 1.49s into the shell read -> still "Starting Shaman…".
        rt.frame(1.09);
        assert_eq!(text_of(&rt, "starting"), STARTING);
        // 1.50s into the shell read -> switches to "Reading your shell's environment…".
        rt.frame(0.02);
        assert_eq!(
            text_of(&rt, "starting"),
            "Reading your shell's environment…"
        );
        // Once the shell read finishes and the Server begins launching, it returns to "Starting Shaman…".
        land(&mut rt, StartEvent::Stage(ConnectStage::Starting));
        assert_eq!(text_of(&rt, "starting"), STARTING);
    }

    #[test]
    fn the_reading_environment_threshold_is_injectable_and_fast_reads_never_name_it() {
        let Opened { mut rt, .. } = opened();
        rt.state.timings.quiet_start = Duration::from_millis(100);
        rt.state.timings.reading_environment = Duration::from_millis(300);
        land(&mut rt, StartEvent::Stage(ConnectStage::ReadingEnvironment));
        rt.frame(0.15);
        assert_eq!(text_of(&rt, "starting"), STARTING);
        // A fast read finishing before the injected threshold never names the shell read.
        land(&mut rt, StartEvent::Stage(ConnectStage::Starting));
        rt.frame(1.0);
        assert_eq!(text_of(&rt, "starting"), STARTING);

        // Entering ReadingEnvironment again times freshly from the injected threshold.
        land(&mut rt, StartEvent::Stage(ConnectStage::ReadingEnvironment));
        rt.frame(0.29);
        assert_eq!(text_of(&rt, "starting"), STARTING);
        rt.frame(0.02);
        assert_eq!(text_of(&rt, "starting"), READING_ENVIRONMENT);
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
    fn what_is_copied_of_a_wire_that_differs_keeps_none_of_the_launchers_words() {
        // The failure as the app makes it of the launcher's, whose words are a terminal's.
        let state = tempfile::tempdir().unwrap();
        let client = ManagedClientConfig::new(state.path(), "issue-858").unwrap();
        let said = shaman_managed_client::AnotherRelease::Updated.in_a_terminal();
        let launcher =
            shaman_managed_client::StartupError::standing_in(StartupFailure::WireDiffers, said);
        let failure = StartFailure::of_connect(&anyhow::Error::new(launcher), &client);
        let Opened {
            mut rt, recorded, ..
        } = opened();
        land(&mut rt, StartEvent::Failed(failure));
        press(&mut rt, "copy-details");
        press(&mut rt, "details/trigger");
        let copied = recorded.copied.borrow();
        assert!(!copied[0].contains(said), "{copied:?}");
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
        let exit = anyhow::Error::new(shaman_managed_client::StartupError::standing_in(
            StartupFailure::Exited,
            "detached Shaman server exited before it was ready",
        ));
        let refused = ManagedClientConfig::new(state.path(), "not a channel")
            .err()
            .unwrap();
        let unreadable = "neither"
            .parse::<shaman_managed_client::channel::IdentityStoreChoice>()
            .err()
            .unwrap()
            .context("read SHAMAN_IDENTITY_STORE");
        let met = [
            StartFailure::of_connect(&exit, &client),
            StartFailure::of_connect(&refused, &client),
            StartFailure::unconfigured(&unreadable),
        ];
        assert_eq!(
            met.each_ref().map(|failure| failure.cause.clone()),
            [exited(), Cause::Unexplained, Cause::Unconfigured]
        );
        for failure in &met {
            let said = cause(&failure.cause, true);
            let raw = failure.error.clone().unwrap_or_else(|| exit.to_string());
            assert!(!said.contains(&raw), "{said}");
        }
        let mut causes = vec![
            Cause::Missing {
                carried: "shaman".into(),
            },
            wire_differs(),
            Cause::Startup(StartupFailure::WireDiffers),
            Cause::AnotherRelease(AnotherRelease::ServerNewer),
            Cause::AnotherRelease(AnotherRelease::ServerOlder),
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
            .chain([
                START_FAILED.to_owned(),
                STARTING.to_owned(),
                READING_ENVIRONMENT.to_owned(),
            ])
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
    fn a_run_that_fails_once_attached_stands_failed_until_asked_again() {
        // The start hands its client to the run once attached, and fails no more; the run fails where its client
        // stops or the open Session's stream fails past mending, and leaves the window no Server to draw from.
        let Opened {
            mut rt,
            mut requests,
            ..
        } = opened();
        land(&mut rt, answered());
        land(
            &mut rt,
            server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
        );
        assert!(find(&rt, "main").is_some());
        land(&mut rt, failed(exited()));
        assert!(find(&rt, "main").is_none());
        assert_eq!(text_of(&rt, "failure-title"), START_FAILED);
        press(&mut rt, "try-again");
        assert_eq!(requests.try_next(), Some(StartRequest::Start));
    }

    #[test]
    fn each_state_and_its_words_is_a_scene() {
        let drawn = |name: &str| {
            let Opened { mut rt, .. } = opened();
            pose(&mut rt, name);
            rt
        };
        let rt = drawn("opening");
        assert!(find(&rt, "whole-window").is_some());
        assert!(find(&rt, "starting").is_none());
        assert_eq!(text_of(&drawn("starting"), "starting"), STARTING);
        assert_eq!(
            text_of(&drawn("starting-reading-environment"), "starting"),
            READING_ENVIRONMENT
        );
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
        let rt = drawn("stopped");
        assert_eq!(text_of(&rt, "state-title"), STOPPED);
        assert_eq!(text_of(&rt, "state-says"), STOPPED_SAYS);
        for (scene, release) in [
            ("another-release-updated", AnotherRelease::Updated),
            ("another-release-newer", AnotherRelease::ServerNewer),
            ("another-release-older", AnotherRelease::ServerOlder),
        ] {
            assert_eq!(
                text_of(&drawn(scene), "state-title"),
                reads(release.in_a_window()),
                "{scene}"
            );
        }
        let rt = drawn("does-not-last-mac");
        assert_eq!(text_of(&rt, "state-title"), MOVE_TO_APPLICATIONS);
        assert_eq!(text_of(&rt, "state-says"), MOVE_TO_APPLICATIONS_SAYS);
        for scene in ["does-not-last-windows", "does-not-last-linux"] {
            let rt = drawn(scene);
            assert_eq!(
                text_of(&rt, "state-title"),
                MOVE_OUT_OF_TEMPORARY,
                "{scene}"
            );
            assert!(
                text_of(&rt, "state-says").contains("a temporary folder"),
                "{scene}"
            );
        }
    }

    // ---- Stopped, another release and a path that does not last ----

    /// The scene of every state that waits on its reader with "Quit": stopped, each side of another release, and each
    /// platform's path that does not last.
    const WAITING: [&str; 7] = [
        "stopped",
        "another-release-updated",
        "another-release-newer",
        "another-release-older",
        "does-not-last-mac",
        "does-not-last-windows",
        "does-not-last-linux",
    ];

    /// What a sentence holding a code span reads as, its backticks taken out.
    fn reads(said: &str) -> String {
        said.replace('`', "")
    }

    /// A window attached to its Server, its Settings arrived.
    fn attached() -> Opened {
        let mut opened = opened();
        land(&mut opened.rt, answered());
        land(
            &mut opened.rt,
            server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
        );
        assert!(find(&opened.rt, "main").is_some());
        opened
    }

    /// The keys of the buttons the window itself draws, in the order they stand: the caption buttons Rune draws over
    /// its band on Windows aside.
    fn buttons(rt: &Runtime<Window>) -> Vec<String> {
        let (captions, buttons): (Vec<_>, Vec<_>) = rt
            .elements()
            .into_iter()
            .filter(|e| e.role == "button" && !e.exiting)
            .filter_map(|e| e.key)
            .partition(|key| key.starts_with("rune-caption-"));
        let drawn: &[&str] = if cfg!(windows) {
            &[
                "rune-caption-minimize",
                "rune-caption-maximize",
                "rune-caption-close",
            ]
        } else {
            &[]
        };
        assert_eq!(captions, drawn);
        buttons
    }

    fn focused(rt: &Runtime<Window>) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key)
    }

    fn key(rt: &mut Runtime<Window>, key: rune::Key) {
        rt.key(rune::KeyEvent {
            key,
            mods: rune::Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    fn stands_stopped(rt: &Runtime<Window>) {
        assert!(find(rt, "main").is_none(), "the panes are gone");
        assert_eq!(text_of(rt, "state-title"), "Shaman's server was stopped");
        assert_eq!(
            text_of(rt, "state-says"),
            "Sessions are kept. Start the server to carry on."
        );
        assert_eq!(buttons(rt), ["start-server", "quit"]);
        for (key, label) in [("start-server", "Start server"), ("quit", "Quit")] {
            assert_eq!(element(rt, key).label.as_deref(), Some(label));
        }
    }

    #[test]
    fn after_a_manual_stop_the_window_stays_offering_start_server_and_quit() {
        let Opened { mut rt, .. } = attached();
        land(&mut rt, StartEvent::Stopped);
        stands_stopped(&rt);
        assert_eq!(text_of(&rt, "channel"), "debug");
    }

    #[test]
    fn a_stop_that_lands_while_starting_comes_to_the_same_state() {
        let Opened { mut rt, .. } = opened();
        land(&mut rt, StartEvent::Stage(ConnectStage::Starting));
        land(&mut rt, answered());
        land(&mut rt, StartEvent::Stopped);
        stands_stopped(&rt);
    }

    #[test]
    fn after_a_stop_nothing_starts_until_start_server_is_pressed() {
        let Opened {
            mut rt,
            mut requests,
            ..
        } = attached();
        land(&mut rt, StartEvent::Stopped);
        for _ in 0..10 {
            rt.frame(60.0);
        }
        assert_eq!(requests.try_next(), None, "nothing starts by itself");
        press(&mut rt, "start-server");
        assert_eq!(requests.try_next(), Some(StartRequest::Start));
        assert_eq!(requests.try_next(), None);
        assert!(find(&rt, "state-title").is_none());
        rt.frame(0.5);
        assert_eq!(text_of(&rt, "starting"), STARTING);
        // And the start attaches as after any restart.
        land(&mut rt, answered());
        land(
            &mut rt,
            server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
        );
        assert!(find(&rt, "main").is_some());
    }

    /// Whether the window's model holds an ask for a new instance of its Server not yet answered.
    fn new_instance_asked(rt: &Runtime<Window>) -> bool {
        rt.state.model.connection().new_instance_asked()
    }

    #[test]
    fn start_server_that_launches_a_server_asked_for_the_instance_it_brings() {
        let Opened { mut rt, .. } = attached();
        land(&mut rt, StartEvent::Stopped);
        press(&mut rt, "start-server");
        assert!(!new_instance_asked(&rt), "nothing launched yet");

        land(&mut rt, StartEvent::Stage(ConnectStage::Finding));
        land(&mut rt, StartEvent::Stage(ConnectStage::Starting));
        assert!(
            new_instance_asked(&rt),
            "the start launched the Server it brings"
        );
        running_as(&mut rt, uuid::Uuid::new_v4());
        assert!(
            !new_instance_asked(&rt),
            "answered by the Server the start brought, so a later one is a restart unasked"
        );
    }

    #[test]
    fn try_again_that_launches_a_server_asked_for_the_instance_it_brings() {
        let Opened { mut rt, .. } = attached();
        land(&mut rt, failed(exited()));
        press(&mut rt, "try-again");
        land(&mut rt, StartEvent::Stage(ConnectStage::Starting));
        assert!(new_instance_asked(&rt));
    }

    /// A start that launched a Server and then failed asked for an instance that never answered: the next "Try
    /// again", finding a Server someone else started, did not ask for it.
    #[test]
    fn a_start_that_launches_and_fails_asks_for_nothing_after() {
        let Opened { mut rt, .. } = attached();
        land(&mut rt, failed(exited()));
        press(&mut rt, "try-again");
        land(&mut rt, StartEvent::Stage(ConnectStage::Starting));
        assert!(new_instance_asked(&rt));

        land(&mut rt, failed(exited()));
        assert!(!new_instance_asked(&rt), "the start that asked has failed");
        press(&mut rt, "try-again");
        land(&mut rt, StartEvent::Stage(ConnectStage::Finding));
        land(&mut rt, StartEvent::Stage(ConnectStage::Attaching));
        assert!(!new_instance_asked(&rt));
    }

    /// Someone else's replacement ended the run; "Try again" finds the Server that replaced it running, which this
    /// window did not start, so its answering tells the reader that work in progress was stopped.
    #[test]
    fn try_again_that_finds_a_server_running_did_not_ask_for_it() {
        let Opened { mut rt, .. } = attached();
        land(&mut rt, failed(exited()));
        press(&mut rt, "try-again");
        land(&mut rt, StartEvent::Stage(ConnectStage::Finding));
        land(&mut rt, StartEvent::Stage(ConnectStage::Attaching));
        assert!(!new_instance_asked(&rt), "nothing this start launched");
        running_as(&mut rt, uuid::Uuid::new_v4());
        assert!(!new_instance_asked(&rt));
    }

    #[test]
    fn a_state_that_waits_on_its_reader_is_not_moved_by_what_a_start_says_after() {
        let Opened { mut rt, .. } = opened();
        land(&mut rt, failed(exited()));
        land(&mut rt, StartEvent::Stopped);
        land(
            &mut rt,
            StartEvent::AnotherRelease(AnotherRelease::ServerNewer),
        );
        assert_eq!(text_of(&rt, "failure-title"), START_FAILED);
        let Opened { mut rt, .. } = attached();
        land(
            &mut rt,
            StartEvent::AnotherRelease(AnotherRelease::ServerOlder),
        );
        land(&mut rt, StartEvent::Stopped);
        assert!(text_of(&rt, "state-title").starts_with("An older shaman"));
    }

    #[test]
    fn another_release_says_which_side_to_update_and_offers_quit_alone() {
        for (release, said) in [
            (
                AnotherRelease::Updated,
                "Shaman was updated. Quit and open it again.",
            ),
            (
                AnotherRelease::ServerNewer,
                "A newer Shaman is running on this machine. Update this app.",
            ),
            (
                AnotherRelease::ServerOlder,
                "An older shaman started on this machine. Update that one, then open Shaman again.",
            ),
        ] {
            let Opened { mut rt, .. } = attached();
            land(&mut rt, StartEvent::AnotherRelease(release));
            assert!(find(&rt, "main").is_none());
            let title = text_of(&rt, "state-title");
            assert_eq!(title, said);
            assert_eq!(title, reads(release.in_a_window()));
            assert!(find(&rt, "state-says").is_none());
            assert_eq!(buttons(&rt), ["quit"], "{release:?}");
            assert!(
                !title.chars().any(|c| c.is_ascii_digit()),
                "neither side's number is shown: {title}"
            );
            assert!(!title.to_lowercase().contains("version"), "{title}");
            assert_eq!(text_of(&rt, "channel"), "debug");
        }
    }

    #[test]
    fn a_release_that_meets_another_as_it_starts_says_which_side_to_update() {
        let Opened { mut rt, .. } = opened();
        rt.update(|window, _| window.development = false);
        land(&mut rt, StartEvent::Stage(ConnectStage::Finding));
        land(&mut rt, StartEvent::AnotherRelease(AnotherRelease::Updated));
        assert_eq!(
            text_of(&rt, "state-title"),
            "Shaman was updated. Quit and open it again."
        );
        assert_eq!(buttons(&rt), ["quit"]);
    }

    #[test]
    fn in_development_a_wire_that_differs_as_it_starts_says_to_build_both_together() {
        let Opened { mut rt, .. } = opened();
        rt.update(|window, _| window.development = true);
        land(&mut rt, StartEvent::AnotherRelease(AnotherRelease::Updated));
        let cause = text_of(&rt, "failure-cause");
        assert!(
            cause.contains("build both together with scripts/desktop-dev.sh"),
            "{cause}"
        );
        assert!(find(&rt, "try-again").is_none());
        // Once attached, a development build says what a release says.
        let Opened { mut rt, .. } = attached();
        rt.update(|window, _| window.development = true);
        land(&mut rt, StartEvent::AnotherRelease(AnotherRelease::Updated));
        assert_eq!(
            text_of(&rt, "state-title"),
            "Shaman was updated. Quit and open it again."
        );
    }

    #[test]
    fn the_older_shaman_is_set_as_code() {
        let (read, spans) = prose(AnotherRelease::ServerOlder.in_a_window());
        let [span] = spans.as_slice() else {
            panic!("{spans:?}");
        };
        assert!(span.mono);
        assert_eq!(&read[span.start as usize..span.end as usize], "shaman");
        assert_eq!(
            prose("no code here"),
            ("no code here".to_owned(), Vec::new())
        );
    }

    #[test]
    fn a_path_that_does_not_last_reads_in_each_platforms_words_with_quit_alone() {
        let Opened { mut rt, .. } = opened();
        pose(&mut rt, "does-not-last-mac");
        assert_eq!(
            text_of(&rt, "state-title"),
            "Move Shaman to your Applications folder"
        );
        assert_eq!(
            text_of(&rt, "state-says"),
            "Shaman is running from a disk image or a temporary place. Move it to Applications and open it from there."
        );
        assert_eq!(buttons(&rt), ["quit"]);
        assert_eq!(text_of(&rt, "channel"), "debug");
        // A Mac says the same of a temporary place.
        let temporary = DoesNotLast::Temporary("/private/var/folders".into());
        assert_eq!(
            does_not_last_words(Platform::Mac, &temporary),
            does_not_last_words(Platform::Mac, &DoesNotLast::DiskImage)
        );
        for (scene, folder) in [
            (
                "does-not-last-windows",
                r"C:\Users\someone\AppData\Local\Temp",
            ),
            ("does-not-last-linux", "/tmp"),
        ] {
            let Opened { mut rt, .. } = opened();
            pose(&mut rt, scene);
            assert_eq!(
                text_of(&rt, "state-title"),
                "Move Shaman out of the temporary folder"
            );
            assert_eq!(
                text_of(&rt, "state-says"),
                format!(
                    "Shaman is running from a temporary folder, {folder}. Move it to a folder of your own and \
                     open it from there."
                ),
            );
            assert_eq!(buttons(&rt), ["quit"], "{scene}");
        }
    }

    #[test]
    fn quit_quits_the_app_from_each_state_that_offers_it() {
        for scene in WAITING {
            let Opened {
                mut rt,
                mut requests,
                recorded,
            } = opened();
            pose(&mut rt, scene);
            press(&mut rt, "quit");
            assert_eq!(*recorded.quits.borrow(), 1, "{scene}");
            assert_eq!(requests.try_next(), None, "{scene} started nothing");
        }
    }

    #[test]
    fn a_states_main_button_holds_the_keys_and_quit_is_reached_by_tab() {
        let Opened {
            mut rt,
            mut requests,
            recorded,
        } = attached();
        land(&mut rt, StartEvent::Stopped);
        assert_eq!(focused(&rt).as_deref(), Some("start-server"));
        key(&mut rt, rune::Key::Tab);
        assert_eq!(focused(&rt).as_deref(), Some("quit"));
        key(&mut rt, rune::Key::Text(" ".into()));
        assert_eq!(*recorded.quits.borrow(), 1, "Space pressed Quit");
        assert_eq!(requests.try_next(), None);
        // Return stays the main button's wherever focus is, as AppKit's default button does.
        key(&mut rt, rune::Key::Enter);
        assert_eq!(requests.try_next(), Some(StartRequest::Start));
        assert_eq!(*recorded.quits.borrow(), 1);

        let Opened {
            mut rt,
            mut requests,
            ..
        } = attached();
        land(&mut rt, StartEvent::Stopped);
        key(&mut rt, rune::Key::Enter);
        assert_eq!(
            requests.try_next(),
            Some(StartRequest::Start),
            "Return pressed Start server"
        );

        // Where "Quit" is the only action, it holds the keys.
        for scene in ["another-release-newer", "does-not-last-linux"] {
            let Opened {
                mut rt, recorded, ..
            } = opened();
            pose(&mut rt, scene);
            rt.frame(0.0);
            assert_eq!(focused(&rt).as_deref(), Some("quit"), "{scene}");
            key(&mut rt, rune::Key::Enter);
            assert_eq!(*recorded.quits.borrow(), 1, "{scene}");
        }

        // And a start that failed hands them to "Try again".
        let Opened { mut rt, .. } = opened();
        land(&mut rt, failed(exited()));
        assert_eq!(focused(&rt).as_deref(), Some("try-again"));
    }

    #[test]
    fn the_release_channel_is_named_in_none_of_these_states_and_another_is_in_each() {
        for scene in WAITING {
            let Opened { mut rt, .. } = opened_on(Channel::RELEASE);
            pose(&mut rt, scene);
            assert!(find(&rt, "channel").is_none(), "{scene}");
            let Opened { mut rt, .. } = opened_on("issue-886");
            pose(&mut rt, scene);
            assert_eq!(text_of(&rt, "channel"), "issue-886", "{scene}");
        }
    }

    #[test]
    fn no_state_says_version_or_capitalises_a_domain_term() {
        let mut said = vec![
            STOPPED.to_owned(),
            STOPPED_SAYS.to_owned(),
            MOVE_TO_APPLICATIONS.to_owned(),
            MOVE_TO_APPLICATIONS_SAYS.to_owned(),
        ];
        for platform in Platform::ALL {
            let (title, says) =
                does_not_last_words(platform, &DoesNotLast::Temporary("/tmp".into()));
            said.extend([title, says]);
            let (title, says) = does_not_last_words(platform, &DoesNotLast::DiskImage);
            said.extend([title, says]);
        }
        for release in RELEASES {
            said.push(release.in_a_window().to_owned());
        }
        for said in said {
            assert!(!said.to_lowercase().contains("version"), "{said}");
            // "Sessions" begins a sentence, as ordinary English capitalises it.
            for term in ["Server", "Channel", "Client", "Manual stop"] {
                assert!(!said.contains(term), "{said}");
            }
        }
    }

    #[test]
    fn end_run_clears_palette_pickers_diff_sheet_and_picture_viewer_before_reattach() {
        let reattach = |rt: &mut rune::Runtime<crate::window::Window>| {
            let (replier, _replies) = shaman_client_runtime::replies();
            land(rt, StartEvent::Running(replier));
            land(rt, answered());
            land(
                rt,
                server(ManagedEvent::SettingsSnapshot(SettingsSnapshot::default())),
            );
            rt.frame(0.0);
        };

        // 1. Command Palette open -> Stopped (`end_run`) -> Start server & reattach: palette stays closed.
        let Opened {
            mut rt,
            mut requests,
            ..
        } = attached();
        rt.update(|window, _| {
            assert!(window.open_palette());
            window.palette.search = rune::TextEdit::new("move");
            window.palette.search.focused = true;
            window.model.command_palette_mut().set_query("move");
        });
        rt.frame(0.0);
        assert!(rt.state.model.command_palette().is_open());
        land(&mut rt, StartEvent::Stopped);
        assert!(!rt.state.model.command_palette().is_open());
        assert!(rt.state.palette.return_to.is_none());
        assert!(rt.state.palette.search.text.is_empty());
        press(&mut rt, "start-server");
        assert_eq!(requests.try_next(), Some(StartRequest::Start));
        reattach(&mut rt);
        assert!(!rt.state.model.command_palette().is_open());
        assert!(find(&rt, crate::palette::PALETTE_PANEL_KEY).is_none());

        // 2. Picker (Workspace Picker) open -> Stopped (`end_run`) -> reattach: picker stays closed.
        rt.update(|window, _| window.open_workspace_picker());
        rt.frame(0.0);
        assert!(rt.state.has_picker_open());
        land(&mut rt, StartEvent::Stopped);
        assert!(!rt.state.has_picker_open());
        reattach(&mut rt);
        assert!(!rt.state.has_picker_open());

        // 3. Diff Sheet open -> Stopped (`end_run`) -> reattach: Diff Sheet stays closed.
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, "diff-sheet");
        assert!(rt.state.model.diff_sheet().is_some());
        rt.update(|window, _| window.end_run());
        assert!(rt.state.model.diff_sheet().is_none());
        reattach(&mut rt);
        assert!(rt.state.model.diff_sheet().is_none());
        assert!(find(&rt, crate::diff_sheet::DIFF_SHEET_KEY).is_none());

        // 4. Picture Viewer open -> Stopped (`end_run`) -> reattach: Picture Viewer stays closed.
        let mut rt = Opening::new().open().rt;
        pose(&mut rt, "pictures-viewer");
        assert!(rt.state.viewer_open());
        rt.update(|window, _| window.end_run());
        assert!(!rt.state.viewer_open());
        reattach(&mut rt);
        assert!(!rt.state.viewer_open());
        assert!(find(&rt, crate::pictures::VIEWER_SCRIM_KEY).is_none());
    }
}
