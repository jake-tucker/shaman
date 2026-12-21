//! Terminal lifecycle and the async run loop: the terminal session guard, and
//! the `tokio::select!` loop that reads the terminal, hands the Application
//! each event the runtime it runs on hands out, and hands the runtime back
//! what the Application asks, between frames.
//!
//! What the loop does besides the terminal — reading the Servers' streams,
//! carrying out what a transition asks, recovering and the timers that wake
//! it — is `shaman-client-runtime`'s, and the TUI is its first Client: it
//! supplies the clipboard, opening a link, turning an Attachment's bytes into
//! a thumbnail, and its own requests ([`own`]).

use std::{
    future::pending,
    ops::ControlFlow,
    path::PathBuf,
    pin::Pin,
    time::{Duration, Instant},
};

use crate::managed_client::{ManagedClient, SESSION_EVENT_CAPACITY};
use anyhow::{Result, anyhow};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use crossterm::{
    cursor::{Hide, Show},
    event::{
        DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange,
        Event as InputEvent,
    },
    execute,
    style::available_color_count,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::StreamExt;
use ratatui::{
    Frame, Terminal,
    backend::{Backend, CrosstermBackend},
};
use shaman_client_model::entrance::ClientTransition;
use shaman_client_runtime::{
    Ask, Event, Reply, Runtime, RuntimeEvent, RuntimeRequest, RuntimeTimings, Ticket, Wants,
    Whereabouts,
};
use termina::Terminal as _;

use super::ClipboardContent;
use super::WorkspaceResolutionSurface;
use super::commands::SemanticCommandId;
use super::shimmer;
use super::state::{Application, ApplicationEvent, ApplicationTransition, CommandId};
use crate::terminal::{
    CellSize, GraphicsReply, TerminalEvents, TerminalFacts, TerminalInput, request_terminal_colors,
};
use own::{
    ModelPickerResult, OwnSubmissionResult, PairingResult, ThumbnailAsk, TuiAnswer, TuiClient,
    TuiRequest,
};

const RECONNECT_GRACE_PERIOD: Duration = Duration::from_secs(1);

/// How many Session events already waiting join one frame. It is what a
/// Session subscription holds, so the run that built up while the last frame
/// drew is taken in one frame, while a stream refilling the subscription as
/// it is emptied cannot keep input and the frame waiting past it.
const SESSION_EVENT_BATCH: usize = SESSION_EVENT_CAPACITY;

/// How many input events already waiting join one frame, so a continuous
/// flood of them cannot keep the frame waiting.
const INPUT_EVENT_BATCH: usize = 128;

mod clipboard_reader;
mod clipboard_thread;
pub(super) mod frame_backend;
mod own;

/// termina's own writer is 128 bytes on Windows and 4 KiB on Unix, so a frame
/// of a few KiB reached the console as dozens of writes and the terminal could
/// repaint between any two of them. A frame-sized buffer, flushed once per
/// frame, complements DEC 2026 rather than replacing it: it is what keeps the
/// bracket and its contents in one write on terminals that honour the mode,
/// and what keeps the diff contiguous on those that do not.
const FRAME_BUFFER_CAPACITY: usize = 64 * 1024;

/// The production terminal: crossterm over a frame-sized buffer over the
/// platform terminal, each draw reaching it as one whole frame.
type TuiTerminal = Terminal<
    frame_backend::FrameBackend<CrosstermBackend<std::io::BufWriter<termina::PlatformTerminal>>>,
>;

/// The runtime the TUI runs on, and what it is handed and asked.
type TuiRuntime = Runtime<TuiClient>;
type TuiAsk = Ask<TuiClient>;
type TuiEvent = Event<TuiClient>;

/// Runs the TUI over `client` until its reader leaves, or until Shaman was
/// updated under it, which it says for its caller to hand over to the new
/// build. `updates_dir` is where this machine's updater keeps an apply
/// helper's journal, which the TUI follows an apply through.
pub async fn run(
    client: ManagedClient,
    updates_dir: Option<PathBuf>,
) -> Result<super::update::RunEnd> {
    let workspace =
        std::env::current_dir().map_err(|error| anyhow!("read current workspace: {error}"))?;
    let mut session = TerminalSession::enter()?;
    let mut input = TerminalEvents::open()?;
    // A window that reports its pixels spares the probe asking for the cell
    // size; one that cannot say is asked instead.
    let cell_size = session
        .terminal
        .backend_mut()
        .window_size()
        .ok()
        .and_then(CellSize::from_window);
    let terminal_facts = TerminalFacts::unprobed(available_color_count() == u16::MAX)
        .with_hyperlinks(TerminalFacts::hyperlinks_from_environment())
        .with_multiplexer(TerminalFacts::multiplexed_from_environment())
        .with_terminal_program(std::env::var("TERM_PROGRAM").ok().as_deref())
        .with_cell_size(cell_size);
    input.request_probe(session.terminal.backend_mut(), &terminal_facts)?;
    run_loop(
        &mut session.terminal,
        client,
        workspace,
        terminal_facts,
        input,
        updates_dir,
    )
    .await
}

/// How the run loop leaves the screen when an event ends the run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Exit {
    /// Stop immediately.
    Now,
    /// Render one last frame so the closing state reaches the screen first.
    AfterFinalFrame,
}

/// The run loop's mutable world: the Application it feeds, the runtime that
/// reads its Servers and carries out what it asks, and the wakeups that are
/// the terminal's own.
struct RunLoop {
    application: Application,
    runtime: TuiRuntime,
    /// The wakeup at the composer's caret's next blink, paired with that
    /// moment. Armed only while a frame draws a caret that blinks, so a caret
    /// behind an overlay, or steady in a window without the keys, wakes
    /// nothing (ADR 0075).
    caret_blink: Option<(Instant, Pin<Box<tokio::time::Sleep>>)>,
    /// The wakeup at the next moment the line above the open Session's
    /// composer, or a countdown on Settings → Integrations or in the Issues
    /// browser, changes of its own accord, paired with that moment. For the line: once when
    /// a countdown comes to stand, once a second while it counts, and once
    /// when what it counts to arrives; one wakeup before each countdown
    /// stands and none once the last has ended. The once-a-second wakeups
    /// are bounded by the countdown's own length, and nothing wakes for a
    /// countdown no frame lays out (ADR 0009). Each sync sets the deadline
    /// afresh from the wall clock, since the sleep is monotonic and does not
    /// follow a suspend, so any event after a resume puts the wakeup right.
    composer_top_change: Option<(
        crate::protocol::SessionTimestamp,
        Pin<Box<tokio::time::Sleep>>,
    )>,
    /// Set by anything that changes what is on screen, so an event the user
    /// cannot see costs no frame.
    needs_redraw: bool,
    /// Whether the terminal is reporting the pointer's every move.
    pointer_motion: PointerMotion,
}

async fn run_loop(
    terminal: &mut TuiTerminal,
    client: ManagedClient,
    workspace: PathBuf,
    terminal_facts: TerminalFacts,
    mut input: TerminalEvents,
    updates_dir: Option<PathBuf>,
) -> Result<super::update::RunEnd> {
    let config_root = client.config_dir().map(PathBuf::from);
    let application = Application::new(workspace, terminal_facts);
    let application = match config_root {
        Some(config_root) => application.with_config_root(config_root),
        None => application,
    };
    let mut run = RunLoop::with_own(application, client, TuiClient::new(), updates_dir);
    let mut clipboard = clipboard_thread::ClipboardThread::new(native_clipboard);
    let mut delivery = ClipboardDelivery::default();
    loop {
        run.sync();
        // Before the frame, so a line the wall clock has moved past while no
        // wakeup came — as across a suspend — is drawn by this frame.
        run.redraw_passed_composer_top_change();
        let mut after_frame = Vec::new();
        if run.needs_redraw && run.application.first_frame_ready() {
            draw_frame(
                terminal,
                run.application.terminal_facts.hyperlinks,
                |frame| render_with_caret(&run.application, frame),
            )?;
            run.needs_redraw = false;
            // A frame is what learns which thumbnails and visual stills in view need fetching.
            run.fetch_wanted_thumbnails(&mut after_frame);
            run.fetch_wanted_visual_stills(&mut after_frame);
            // And whether a Notice could be shown, which is when one of a
            // Relay needing a login is claimed of the Server.
            run.claim_relay_notices(&mut after_frame);
        }
        // Ask for pointer motion only while a list follows it or a
        // reference can tell the reader more on hover.
        let wanted = run.application.wants_pointer_motion();
        if let Err(error) = run
            .pointer_motion
            .follow(wanted, &mut TerminalOutput(terminal.backend_mut()))
        {
            tracing::warn!(%error, "could not change pointer motion reporting");
        }
        // Rendering records which animation is actually visible, including a
        // Working Indicator that may have scrolled out of the viewport, so
        // what the runtime keeps is told it once the frame is drawn.
        run.keep(after_frame);
        sync_caret_blink(&mut run.caret_blink, run.application.caret_blink_deadline());
        run.sync_composer_top_change();
        // Every arm reports through ControlFlow so the events that can end
        // the run -- a Provider shutdown and the exit command -- leave by the
        // same path as the input stream closing.
        let state = &run.application.state;
        let now = state.invite_now();
        let tick = state
            .model
            .private_invite(now)
            .filter(|_| state.serve_overlay.showing_invite())
            .map(|i| {
                i.expires_at
                    .duration_since(now)
                    .unwrap_or_default()
                    .min(Duration::from_secs(1))
            });
        let step = tokio::select! {
            ()=tokio::time::sleep(tick.unwrap_or_default()),if tick.is_some()=>{run.needs_redraw=true; ControlFlow::Continue(())}
            text = delivery.terminal_copy() => {
                copy_to_terminal(&mut TerminalOutput(terminal.backend_mut()), &text);
                if let Some(serial)=delivery.invite.take(){
                    run.application.invite_copied(serial,delivery.delivered);
                    run.needs_redraw=true;
                }
                ControlFlow::Continue(())
            }
            // The Application is beside the loop, so whatever the runtime
            // judged still awaited it judged as the Application now stands,
            // and the TUI takes every event it hands out.
            handed = run.runtime.next() => {
                let handed = handed?;
                run.receive(Some(handed.ticket), handed.event)?
            }
            () = wait_for_caret_blink(&mut run.caret_blink) => {
                // The frame reads the caret's phase off the presentation
                // clock, so the wakeup only has to draw it.
                run.caret_blink = None;
                run.needs_redraw = true;
                ControlFlow::Continue(())
            }
            () = wait_for_composer_top_change(&mut run.composer_top_change) => {
                run.wake_for_composer_top_change()
            }
            input_event = input.next() => match input_event {
                Some(Ok(event)) => run.handle_terminal_input(event, terminal.backend_mut(), &mut clipboard, &mut delivery)?,
                Some(Err(error)) => return Err(error.into()),
                None => ControlFlow::Break(Exit::Now),
            },
        };
        // Whatever else is already waiting joins the frame the event that
        // woke the loop draws, unless that event ended the run.
        let step = match step {
            ControlFlow::Continue(()) => {
                run.take_ready_events(
                    &mut input,
                    terminal.backend_mut(),
                    &mut clipboard,
                    &mut delivery,
                )
                .await?
            }
            ended @ ControlFlow::Break(_) => ended,
        };
        if let ControlFlow::Break(exit) = step {
            clipboard.shutdown();
            run.runtime.shutdown();
            delivery.finish(&mut TerminalOutput(terminal.backend_mut()));
            leave_run_loop(terminal, &run.application, exit)?;
            return Ok(run
                .application
                .update_handoff()
                .unwrap_or(super::update::RunEnd::Left));
        }
    }
}

/// The run loop with no terminal around it: the Application and the runtime
/// reading its Servers, driven by a test that presses keys and reads frames.
/// Everything between a key and what a Server answers is what a terminal's
/// loop does.
#[doc(hidden)]
pub struct HeadlessRun(RunLoop);

impl HeadlessRun {
    pub fn new(application: Application, client: ManagedClient) -> Self {
        Self(RunLoop::with_own(
            application,
            client,
            TuiClient::new(),
            None,
        ))
    }

    pub fn application(&self) -> &Application {
        &self.0.application
    }

    /// Delivers one key, paste or pointer event.
    pub fn deliver(&mut self, event: crossterm::event::Event) -> Result<()> {
        let transition = self.0.application.handle_terminal_event(event)?;
        // A test's run ends by being dropped.
        let _ = self.0.dispatch_transition(transition);
        Ok(())
    }

    /// Takes what the Servers answer until `ready` answers something of the
    /// Application.
    pub async fn until<T>(
        &mut self,
        mut ready: impl FnMut(&Application) -> Option<T>,
    ) -> Result<T> {
        loop {
            self.0.sync();
            self.0.keep(Vec::new());
            if let Some(answer) = ready(&self.0.application) {
                return Ok(answer);
            }
            let handed = self.0.runtime.next().await?;
            let _ = self.0.receive(Some(handed.ticket), handed.event)?;
        }
    }
}

fn leave_run_loop(terminal: &mut TuiTerminal, application: &Application, exit: Exit) -> Result<()> {
    if exit == Exit::AfterFinalFrame {
        draw_frame(terminal, application.terminal_facts.hyperlinks, |frame| {
            render_with_caret(application, frame);
        })?;
    }
    Ok(())
}

/// Draws a frame as the terminal is to see it: what the Application renders,
/// and the composer's caret over it (ADR 0075).
fn render_with_caret(application: &Application, frame: &mut ratatui::Frame<'_>) {
    application.render(frame);
    application.render_caret(frame);
}

/// Draws one frame and ends it, so the frame reaches the terminal whole even
/// when the draw fails part way. Why the frame is bracketed, and why a failed
/// one is still ended, is on [`frame_backend::FrameBackend`]. The failure that
/// ended the frame is the one reported.
fn draw_frame<B: Backend + std::io::Write>(
    terminal: &mut Terminal<frame_backend::FrameBackend<B>>,
    hyperlinks: bool,
    render: impl FnOnce(&mut Frame),
) -> std::io::Result<()> {
    frame_backend::begin_frame(hyperlinks);
    let drawn = terminal.draw(render).map(|_| ());
    let ended = terminal.backend_mut().end_frame();
    drawn.and(ended)
}

impl RunLoop {
    #[cfg(test)]
    fn new(application: Application, client: ManagedClient) -> Self {
        Self::with_own(application, client, TuiClient::new(), None)
    }

    /// The run loop over `client`, carrying out the TUI's own requests with
    /// `own`.
    fn with_own(
        application: Application,
        client: ManagedClient,
        own: TuiClient,
        updates_dir: Option<PathBuf>,
    ) -> Self {
        let whereabouts = whereabouts_of(&application);
        let runtime = Runtime::new(
            client,
            own,
            whereabouts,
            RuntimeTimings {
                reconnect_grace: RECONNECT_GRACE_PERIOD,
                unreachable_after: shaman_protocol::DEFAULT_UNREACHABLE_AFTER,
                tick: shimmer::TICK_PERIOD,
                ..RuntimeTimings::default()
            },
        );
        let runtime = match updates_dir {
            Some(updates_dir) => runtime
                .watching_updates(updates_dir, shaman_client_model::update::APPLY_JOURNAL_POLL),
            None => runtime,
        };
        Self {
            application,
            runtime,
            caret_blink: None,
            composer_top_change: None,
            needs_redraw: true,
            pointer_motion: PointerMotion::default(),
        }
    }

    /// Takes in everything already waiting once an event has woken the loop,
    /// so the frame drawn next shows all of it at once rather than one frame
    /// per event.
    ///
    /// Both sources taken from here arrive in runs. While an agent streams,
    /// its Session arrives as one small event per few words of a Message or
    /// chunk of a command's output, and every frame rebuilds the transcript
    /// the streaming Message sits in — its markdown rendered and wrapped
    /// afresh — so a frame per event would cost a rebuild per few words.
    /// Wheel scrolling and key auto-repeat arrive as runs of input, each of
    /// which would otherwise cost a redraw too.
    ///
    /// Neither source is taken from for longer than its bound, so one that
    /// never runs dry holds off neither the other nor the frame: a keypress
    /// made while a Turn streams waits behind at most
    /// [`SESSION_EVENT_BATCH`] Session events, and is drawn in the same
    /// frame as they are. Each source's events are handled in the order it
    /// delivered them, and an event that ends the run ends it before
    /// anything after it is taken.
    async fn take_ready_events<I>(
        &mut self,
        input: &mut I,
        output: &mut impl std::io::Write,
        clipboard: &mut impl NativeClipboardSink,
        delivery: &mut ClipboardDelivery,
    ) -> Result<ControlFlow<Exit>>
    where
        I: futures_util::Stream<Item = std::io::Result<TerminalInput>> + Unpin,
    {
        if let ended @ ControlFlow::Break(_) = self.take_ready_session_events()? {
            return Ok(ended);
        }
        // The stream must be polled with the run loop's own task context: a
        // detached poll (`now_or_never`) would hand the stream a no-op waker,
        // and a Pending poll would then leave nothing to wake this task when
        // the next event arrives, deadlocking all input.
        for _ in 0..INPUT_EVENT_BATCH {
            let pending_input = std::future::poll_fn(|context| {
                std::task::Poll::Ready(match input.poll_next_unpin(context) {
                    std::task::Poll::Ready(event) => Some(event),
                    std::task::Poll::Pending => None,
                })
            })
            .await;
            let Some(pending_input) = pending_input else {
                break;
            };
            let step = match pending_input {
                Some(Ok(event)) => {
                    self.handle_terminal_input(event, output, clipboard, delivery)?
                }
                Some(Err(error)) => return Err(error.into()),
                None => ControlFlow::Break(Exit::Now),
            };
            if step.is_break() {
                return Ok(step);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Applies the Session events that have already arrived, up to
    /// [`SESSION_EVENT_BATCH`] of them, each exactly as it would be had it
    /// woken the loop itself.
    fn take_ready_session_events(&mut self) -> Result<ControlFlow<Exit>> {
        for _ in 0..SESSION_EVENT_BATCH {
            let Some(handed) = self.runtime.ready_session_event()? else {
                break;
            };
            let step = self.receive(Some(handed.ticket), handed.event)?;
            if step.is_break() {
                return Ok(step);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn handle_terminal_input(
        &mut self,
        input: TerminalInput,
        output: &mut impl std::io::Write,
        clipboard: &mut impl NativeClipboardSink,
        delivery: &mut ClipboardDelivery,
    ) -> Result<ControlFlow<Exit>> {
        match input {
            TerminalInput::Event(event) => self.handle_input_event(event, clipboard, delivery),
            TerminalInput::Colors(update) => {
                let mut facts = self.application.terminal_facts;
                facts.merge_probe(update);
                if facts != self.application.terminal_facts {
                    self.application.set_terminal_facts(facts);
                    self.needs_redraw = true;
                }
                Ok(ControlFlow::Continue(()))
            }
            TerminalInput::Graphics(reply) => {
                if let GraphicsReply::Version(version) = &reply {
                    tracing::debug!("the terminal names itself {version:?}");
                }
                let mut facts = self.application.terminal_facts;
                facts.merge_graphics(&reply);
                if facts != self.application.terminal_facts {
                    self.application.set_terminal_facts(facts);
                    self.needs_redraw = true;
                }
                Ok(ControlFlow::Continue(()))
            }
            TerminalInput::Reprobe => {
                request_terminal_colors(output)?;
                Ok(ControlFlow::Continue(()))
            }
        }
    }

    fn handle_input_event(
        &mut self,
        event: InputEvent,
        clipboard: &mut impl NativeClipboardSink,
        delivery: &mut ClipboardDelivery,
    ) -> Result<ControlFlow<Exit>> {
        if matches!(event, InputEvent::Resize(..)) {
            self.needs_redraw = true;
        }
        let input = self.application.take_terminal_event(event)?;
        self.needs_redraw |= input.changed;
        let transition = input.transition;
        if let ApplicationTransition::CopyToClipboard(text) = transition {
            delivery.copy(clipboard, &text);
            let state = &self.application.state;
            delivery.invite = state
                .model
                .private_invite(state.invite_now())
                .filter(|i| i.invite.0 == text.text)
                .map(|i| i.serial);
            return Ok(ControlFlow::Continue(()));
        }
        Ok(self.dispatch_transition(transition))
    }

    /// Hands the runtime what the frame just drawn asks, and what it is to
    /// keep as the Application now stands: the streams it follows and the
    /// timers that wake it.
    fn keep(&mut self, after_frame: Vec<TuiAsk>) {
        let application = &self.application;
        let wants = Wants {
            subagent_tree: application.subagent_tree_request(),
            skills: application
                .skill_catalog_request()
                .filter(|request| !application.has_skill_catalog_for(request)),
            thumbnails: application.awaited_thumbnails(),
            // A terminal links a Forge's images rather than drawing them.
            forge_media: Default::default(),
            visual_stills: application.awaited_visual_stills(),
            // A terminal renders visual stills rather than interactive HTML documents.
            visual_documents: Default::default(),
            visual_exports: application.awaited_visual_exports(),
            awaiting_reconnecting: application.origins_awaiting_reconnecting(),
            awaiting_grace: application.origins_awaiting_grace(),
            opening_loading: application.opening_loading_deadline(),
            tree_loading: application.subagent_tree_loading_deadline(),
            notification_hold: None,
            ticking: application.wants_spinner(),
        };
        let reply = Reply::asking(whereabouts_of(application), after_frame).wanting(wants);
        let _ = self.runtime.carry_out(reply);
    }

    /// Hands the runtime `asks` to carry out, with where the Application now
    /// stands.
    fn carry_out(&mut self, asks: Vec<TuiAsk>) -> ControlFlow<()> {
        self.runtime
            .carry_out(Reply::asking(whereabouts_of(&self.application), asks))
    }

    /// Carries out the transition a terminal command produced, asking the
    /// runtime for whatever it asks of a Server.
    fn dispatch_transition(&mut self, transition: ApplicationTransition) -> ControlFlow<Exit> {
        let mut asks = Vec::new();
        self.asks_for(transition, &mut asks);
        match self.carry_out(asks) {
            ControlFlow::Continue(()) => ControlFlow::Continue(()),
            ControlFlow::Break(()) => ControlFlow::Break(Exit::Now),
        }
    }

    /// What the runtime is asked to carry out for `transition`, in the order
    /// the Application asks it, reading off the Application whatever the
    /// asking names that the transition does not.
    fn asks_for(&mut self, transition: ApplicationTransition, asks: &mut Vec<TuiAsk>) {
        // What the surfaces presenting the Providers asked beside the
        // transition goes out with it, whichever event it answered.
        if let Some(edit) = self.application.take_remote_edit() {
            asks.push(Ask::Runtime(RuntimeRequest::RemoteEdit(edit)));
        }
        for ask in self.application.take_provider_asks() {
            self.asks_for(ask, asks);
        }
        use ApplicationTransition as Transition;
        let runtime = |request| Ask::Runtime(request);
        match transition {
            Transition::Continue => {}
            Transition::PrepareInvite { prepare, .. } => {
                let state = &mut self.application.state;
                if let Some((_, preview)) = state.connect_overlay.preparing() {
                    let ask = state.model.verify_request(
                        prepare,
                        preview.fingerprint.clone(),
                        preview.hostname.clone(),
                    );
                    asks.push(runtime(RuntimeRequest::VerifyInvite(ask)));
                }
            }
            Transition::BeginRelayLogin {
                request,
                address,
                afresh,
            } => {
                if let Some(operation) = self
                    .application
                    .state
                    .model
                    .relay_login_operation(&address, afresh)
                {
                    self.relay_request(request, operation, asks);
                } else {
                    self.application
                        .state
                        .relay_overlay
                        .login_not_begun(request, shaman_client_model::relays::CHANGED);
                    self.application
                        .state
                        .connect_overlay
                        .login_not_begun(request, shaman_client_model::relays::CHANGED);
                }
            }
            Transition::FollowRelayLogins(follows) => {
                for follow in follows {
                    if let Some(login) = self
                        .application
                        .state
                        .relay_overlay
                        .under_way(&follow.address)
                    {
                        self.relay_request(
                            follow.request,
                            shaman_client_model::relays::Operation::Follow(
                                follow.address,
                                login.attempt,
                            ),
                            asks,
                        );
                    }
                }
            }
            Transition::SetRelayServeThrough {
                request,
                address,
                serve_through,
                review,
            } => self.relay_request(
                request,
                shaman_client_model::relays::Operation::Serve(
                    shaman_client_model::relays::ServingReview {
                        address,
                        on: serve_through,
                        listing: review,
                    },
                ),
                asks,
            ),
            Transition::BeginPairing(request) => {
                asks.push(Ask::Own(TuiRequest::Transition(
                    Transition::BeginConnecting,
                )));
                asks.push(Ask::Runtime(RuntimeRequest::Discover(request)));
            }
            Transition::FindMachines(request) => {
                asks.push(Ask::Runtime(RuntimeRequest::Discover(request)))
            }
            Transition::ListRelays(request) => {
                self.relay_request(request, shaman_client_model::relays::Operation::List, asks)
            }
            Transition::AddRelay { request, address } => self.relay_request(
                request,
                shaman_client_model::relays::Operation::Add(address),
                asks,
            ),
            Transition::RemoveRelay {
                request,
                address,
                review,
            } => self.relay_request(
                request,
                shaman_client_model::relays::Operation::Remove(address, review),
                asks,
            ),
            Transition::ActivateServing
            | Transition::TurnOffServingForIdentity
            | Transition::BeginFirstUseIdentity
            | Transition::RetryFirstUseIdentityProbe
            | Transition::PrepareFirstUseIdentity(_) => {
                if let Some(ask) = self.application.state.model.identity_step.ask() {
                    asks.push(runtime(RuntimeRequest::Identity(ask)));
                }
            }
            Transition::Exit => asks.push(Ask::Exit),
            Transition::SessionEnded => asks.push(runtime(RuntimeRequest::EndSubscription)),
            Transition::DetachSession => asks.push(runtime(RuntimeRequest::LeaveSession)),
            Transition::PrepareCheckout {
                attempt_id,
                prompt_id,
                request,
            } => {
                let attempt = super::state::preparation_attempt(attempt_id)
                    .expect("the TUI prepares a Worktree only as the model's attempt");
                asks.push(Ask::Model(ClientTransition::PrepareCheckout {
                    attempt,
                    prompt_id,
                    request,
                }));
            }
            Transition::ReadClipboard(paste) => {
                asks.push(runtime(RuntimeRequest::ReadClipboard(paste)));
            }
            Transition::UploadAttachment { paste, origin, png } => {
                asks.push(runtime(RuntimeRequest::UploadAttachment {
                    paste,
                    origin,
                    png,
                }));
            }
            Transition::CheckAttachments {
                check,
                origin,
                attachments,
            } => asks.push(runtime(RuntimeRequest::CheckAttachments {
                check,
                origin,
                attachments,
            })),
            Transition::FetchAttachment {
                request,
                origin,
                attachment_id,
                cell_size,
                protocol,
            } => asks.push(Ask::Thumbnail {
                request,
                origin,
                attachment_id,
                at: ThumbnailAsk {
                    cell_size,
                    protocol,
                },
            }),
            Transition::FetchVisualStill {
                request,
                session,
                visual_id,
            } => asks.push(runtime(RuntimeRequest::FetchVisualStill {
                request,
                session,
                visual_id,
            })),
            Transition::ExportVisual {
                request,
                session,
                visual_id,
            } => asks.push(runtime(RuntimeRequest::FetchVisualExport {
                request,
                session,
                visual_id,
            })),
            Transition::CreateSession(request) => {
                let attempt = self
                    .application
                    .current_creation_attempt()
                    .unwrap_or_else(|| {
                        shaman_client_model::submission::CreationAttempt::from_count(0)
                    });
                asks.push(Ask::Model(ClientTransition::CreateSession {
                    attempt,
                    request,
                }));
            }
            Transition::AdmitPrompt { session, request } => {
                asks.push(Ask::Model(ClientTransition::AdmitPrompt {
                    session,
                    request,
                }));
            }
            Transition::PromotePrompt { session, prompt_id } => {
                asks.push(Ask::Model(ClientTransition::PromotePrompt {
                    session,
                    prompt_id,
                }));
            }
            Transition::CancelPrompt { session, prompt_id } => {
                asks.push(Ask::Model(ClientTransition::CancelPrompt {
                    session,
                    prompt_id,
                }));
            }
            Transition::InterruptSession { session } => {
                asks.push(Ask::Model(ClientTransition::InterruptSession { session }));
            }
            Transition::CompactSession { session, request } => {
                asks.push(Ask::Model(ClientTransition::CompactSession {
                    session,
                    request,
                }));
            }
            Transition::MoveSession { session, request } => {
                asks.push(Ask::Model(ClientTransition::MoveSession {
                    session,
                    request,
                }));
            }
            Transition::SettleSession { session, settled } => {
                asks.push(Ask::Model(ClientTransition::SettleSession {
                    session,
                    settled,
                }));
            }
            Transition::SubmitDecision {
                session,
                id,
                decision,
            } => {
                asks.push(Ask::Model(ClientTransition::SubmitDecision {
                    session,
                    id,
                    decision,
                }));
            }
            Transition::ReadContextBreakdown {
                session,
                request_id,
            } => asks.push(runtime(RuntimeRequest::ReadContextBreakdown {
                session,
                request_id,
            })),
            Transition::ReadUsageMetrics {
                origin,
                request_id,
                query,
            } => asks.push(runtime(RuntimeRequest::ReadUsageMetrics {
                origin,
                request_id,
                query,
            })),
            Transition::ReadInsightsAndWorkspaces {
                origin,
                request_id,
                query,
                workspaces_request_id,
                workspaces,
            } => asks.push(runtime(RuntimeRequest::ReadInsightsAndWorkspaces {
                origin,
                request_id,
                query,
                workspaces_request_id,
                workspaces,
            })),
            Transition::SubscribeSession(_) => {
                unreachable!("terminal input cannot end a session subscription")
            }
            Transition::ViewSession(reference) => {
                asks.push(Ask::Model(ClientTransition::ViewSession(reference)));
            }
            Transition::ViewAndAttachSession(reference) => {
                asks.push(runtime(RuntimeRequest::ViewAndAttach(reference)));
            }
            Transition::AttachSession(reference) => {
                asks.push(runtime(RuntimeRequest::Attach(reference)));
            }
            Transition::ListSessions(request) => {
                asks.push(runtime(RuntimeRequest::ListSessions(request)));
            }
            Transition::ListWorkspaces(request) => {
                asks.push(runtime(RuntimeRequest::ListWorkspaces(request)));
            }
            Transition::ReconcileCatalogOrigins {
                catalog_origins,
                requests,
            } => asks.push(runtime(RuntimeRequest::ReconcileCatalogOrigins {
                catalog_origins,
                requests,
            })),
            Transition::RetryCatalogOrigin(request) => {
                asks.push(runtime(RuntimeRequest::RetryCatalogOrigin(request)));
            }
            Transition::RefreshSkills(request) => {
                asks.push(runtime(RuntimeRequest::RefreshSkills {
                    outlook: self.application.outlook().clone(),
                    request,
                }));
            }
            Transition::ConfirmLandingAgentSelection(selection) => asks.push(Ask::Model(
                ClientTransition::ConfirmLandingAgentSelection(selection),
            )),
            Transition::UpdateAgentSelection { session, request } => {
                asks.push(Ask::Model(ClientTransition::UpdateAgentSelection {
                    session,
                    request,
                }));
            }
            Transition::TurnOutlook {
                outlook,
                catalog_origins,
            } => {
                asks.push(runtime(RuntimeRequest::TurnOutlook { catalog_origins }));
                self.pending_listing_after_turn(asks);
                // None is begun on a Server that does not let its directories
                // be read.
                if let Some(request_id) = self
                    .application
                    .pending_workspace_resolution(WorkspaceResolutionSurface::Outlook)
                {
                    asks.push(runtime(RuntimeRequest::ResolveWorkspace {
                        outlook,
                        surface: WorkspaceResolutionSurface::Outlook,
                        request_id,
                        request: self.application.current_workspace_request(),
                    }));
                }
                // The Usage Metrics view, open over the turn, reads anew
                // from the Server the Outlook now names.
                let read = self.application.take_metrics_read_after_turn();
                self.asks_for(read, asks);
            }
            Transition::TurnOutlookAndResolveWorkspace {
                outlook,
                catalog_origins,
                request_id,
                request,
            } => {
                asks.push(runtime(RuntimeRequest::TurnOutlook { catalog_origins }));
                self.pending_listing_after_turn(asks);
                asks.push(runtime(RuntimeRequest::ResolveWorkspace {
                    outlook,
                    surface: WorkspaceResolutionSurface::WorkspacePicker,
                    request_id,
                    request,
                }));
            }
            Transition::TurnOutlookAndViewAndAttach {
                session,
                catalog_origins,
            } => {
                asks.push(runtime(RuntimeRequest::TurnOutlook { catalog_origins }));
                self.pending_listing_after_turn(asks);
                asks.push(runtime(RuntimeRequest::ViewAndAttach(session)));
            }
            Transition::FollowRenamedSession {
                session,
                catalog_origins,
            } => {
                asks.push(runtime(RuntimeRequest::LeaveSession));
                asks.push(runtime(RuntimeRequest::ReconcileCatalogOrigins {
                    catalog_origins,
                    requests: Vec::new(),
                }));
                asks.push(runtime(RuntimeRequest::Subscribe(session)));
            }
            Transition::ResolveWorkspace {
                outlook,
                surface,
                request_id,
                request,
            } => asks.push(runtime(RuntimeRequest::ResolveWorkspace {
                outlook,
                surface,
                request_id,
                request,
            })),
            Transition::DetachSessionAndResolveWorkspace {
                outlook,
                request_id,
                request,
            } => {
                asks.push(runtime(RuntimeRequest::LeaveSession));
                asks.push(runtime(RuntimeRequest::ResolveWorkspace {
                    outlook,
                    surface: WorkspaceResolutionSurface::WorkspacePicker,
                    request_id,
                    request,
                }));
            }
            Transition::ResolveSidekickWorkspace {
                outlook,
                request_id,
            } => asks.push(runtime(RuntimeRequest::ResolveSidekickWorkspace {
                outlook,
                request_id,
            })),
            Transition::CancelWorkspaceResolution(surface) => {
                asks.push(runtime(RuntimeRequest::CancelWorkspaceResolution(surface)));
            }
            Transition::ListDirectory {
                outlook,
                listing_id,
                request,
            } => asks.push(runtime(RuntimeRequest::ListDirectory {
                outlook,
                listing_id,
                request,
            })),
            Transition::SetWorkspaceDescription {
                origin,
                workspace_id,
                path,
                description,
            } => asks.push(runtime(RuntimeRequest::SetWorkspaceDescription {
                origin,
                workspace_id,
                path,
                description,
            })),
            Transition::PreviewCheckoutRemoval { request_id, target } => {
                asks.push(runtime(RuntimeRequest::PreviewCheckoutRemoval {
                    outlook: self.application.outlook().clone(),
                    request_id,
                    target,
                }));
            }
            Transition::RemoveCheckout {
                request_id,
                request,
            } => asks.push(runtime(RuntimeRequest::RemoveCheckout {
                outlook: self.application.outlook().clone(),
                request_id,
                request,
            })),
            Transition::CopyToClipboard(_) => {
                unreachable!("clipboard output is handled before task dispatch")
            }
            Transition::OpenHyperlink(target) => {
                asks.push(runtime(RuntimeRequest::OpenLink(target)));
            }
            Transition::DismissIdentitySoftwareNotice { fingerprint } => {
                asks.push(runtime(RuntimeRequest::DismissIdentitySoftwareNotice(
                    crate::protocol::IdentityNoticeDismissal {
                        fingerprint,
                        best_available: None,
                    },
                )));
            }
            Transition::DismissIdentityUpgradeNotice(dismissal) => {
                asks.push(runtime(RuntimeRequest::DismissIdentitySoftwareNotice(
                    dismissal,
                )));
            }
            Transition::RedeemInvite {
                request,
                redemption,
            } => {
                let state = &mut self.application.state;
                if let Some(command) = state
                    .model
                    .retry_pairing_save()
                    .or_else(|| state.model.confirm_pairing(redemption))
                {
                    state.connect_overlay.confirmation = Some((command.reference(), request));
                    asks.push(runtime(RuntimeRequest::Pair(command)));
                } else if let Some((request, prepare)) = state.connect_overlay.retry_prepare() {
                    self.asks_for(Transition::PrepareInvite { request, prepare }, asks)
                }
            }
            own => asks.push(Ask::Own(TuiRequest::Transition(own))),
        }
        if let Some(request) = self.application.state.model.take_relay_request() {
            asks.push(runtime(RuntimeRequest::RelayEntries(request)));
        }
    }

    /// The listing a Sidebar left pending across an Outlook turn.
    fn pending_listing_after_turn(&mut self, asks: &mut Vec<TuiAsk>) {
        match self.application.take_session_listing_transition() {
            listing @ (ApplicationTransition::ListSessions(_)
            | ApplicationTransition::ReconcileCatalogOrigins { .. }
            | ApplicationTransition::ListEverywhereRemotes(_)
            | ApplicationTransition::Continue) => self.asks_for(listing, asks),
            other => unreachable!(
                "a sidebar pending after an outlook turn only lists sessions: {other:?}"
            ),
        }
    }

    /// Tries again at once every Remote out of reach for want of a login at
    /// a Relay the Client has heard is logged in at again.
    fn retries_waiting_on_relays(&mut self, asks: &mut Vec<TuiAsk>) {
        for retry in self.application.take_relay_retries() {
            self.asks_for(retry, asks);
        }
    }

    /// Claims of the Server each Notice of a Relay needing a login the Client
    /// has heard asked for, once a frame that could show it is drawn, to
    /// raise it where the Server gives it this Client.
    fn claim_relay_notices(&mut self, asks: &mut Vec<TuiAsk>) {
        if !self.application.state.model.access_reading().ready {
            return;
        }
        asks.extend(
            self.application
                .take_offer_notice_claims()
                .into_iter()
                .map(|id| Ask::Own(TuiRequest::ClaimOfferNotice(id))),
        );
        asks.extend(
            self.application
                .take_relay_notice_claims()
                .into_iter()
                .map(|(address, lapse)| Ask::Own(TuiRequest::ClaimRelayNotice { address, lapse })),
        );
    }

    /// Fetches every thumbnail the frame just drawn wanted and none is held
    /// or coming for.
    fn fetch_wanted_thumbnails(&mut self, asks: &mut Vec<TuiAsk>) {
        loop {
            let transition = self.application.take_attachment_fetch();
            if transition == ApplicationTransition::Continue {
                return;
            }
            self.asks_for(transition, asks);
        }
    }

    /// Fetches every published HTML visual still the frame just drawn showed
    /// in view and none is held or coming for.
    fn fetch_wanted_visual_stills(&mut self, asks: &mut Vec<TuiAsk>) {
        loop {
            let transition = self.application.take_visual_still_fetch();
            if transition == ApplicationTransition::Continue {
                return;
            }
            self.asks_for(transition, asks);
        }
    }

    /// Takes the Client's current Workspace along with a Move the open Session
    /// has been heard to make, however it was heard: on its stream, in a
    /// snapshot it was attached or reconciled to, or in a Session just created.
    /// Called once per loop iteration, so no event can leave one unasked.
    fn sync_move_follow(&mut self) {
        let mut asks = Vec::new();
        let follow = self.application.take_move_follow();
        self.asks_for(follow, &mut asks);
        let read = self.application.take_move_picker_read();
        self.asks_for(read, &mut asks);
        let _ = self.carry_out(asks);
    }

    /// Abandons the Title proposal held for the rename dialog once the dialog
    /// no longer waits on it — stopped, closed, or its Session gone — so the
    /// request, and the Errand behind it, never runs on unheard.
    fn sync_title_proposal(&mut self) {
        let awaited = self.application.awaited_title_proposal();
        let _ = self.carry_out(vec![Ask::Own(TuiRequest::KeepTitleProposal(awaited))]);
    }

    /// Carries out what the software update asked of this machine's Server's
    /// updater since the last iteration, each once: whatever event, key or
    /// answer asked it, and a rollback's Notice claimed once the last frame
    /// could show it. Called once per loop iteration, so none is left unasked.
    fn sync_update(&mut self) {
        let asks: Vec<_> = self
            .application
            .take_update_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Update(ask)))
            .collect();
        if !asks.is_empty() {
            let _ = self.carry_out(asks);
        }
    }

    fn sync_forge(&mut self) {
        let asks: Vec<_> = self
            .application
            .take_forge_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Forge(ask)))
            .collect();
        if !asks.is_empty() {
            let _ = self.carry_out(asks);
        }
    }

    /// Carries out what the Application's surfaces have asked since the last
    /// turn of the loop, ahead of the frame.
    fn sync(&mut self) {
        self.sync_move_follow();
        self.sync_title_proposal();
        self.sync_interactive_owners();
        self.sync_serving_standing();
        self.sync_update();
        self.sync_wsl();
        self.sync_forge();
        self.sync_issues();
        let searches = Ask::discovery(&mut self.application.state.model.discovery);
        if !searches.is_empty() {
            let _ = self.carry_out(searches);
        }
    }

    fn sync_serving_standing(&mut self) {
        if self.application.take_serving_standing_sync() {
            let _ = self.carry_out(vec![Ask::Own(TuiRequest::ReadServingStanding)]);
        }
    }

    /// Drops any interactive pairing SSE stream whose owning `/serve` or `/pair`
    /// screen is no longer live, so UI closure immediately terminates the
    /// Server-side attempt.
    fn sync_interactive_owners(&mut self) {
        let (desktop, laptop) = self.application.live_interactive_owners();
        let _ = self.carry_out(vec![Ask::Own(TuiRequest::KeepInteractiveOwners {
            desktop,
            laptop,
        })]);
    }

    fn sync_issues(&mut self) {
        let mut asks: Vec<_> = self
            .application
            .take_issues_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Issues(ask)))
            .collect();
        asks.extend(
            self.application
                .take_work_asks()
                .into_iter()
                .map(|ask| Ask::Runtime(RuntimeRequest::Work(Box::new(ask)))),
        );
        asks.extend(
            self.application
                .take_pull_request_asks()
                .into_iter()
                .map(|ask| Ask::Runtime(RuntimeRequest::PullRequestStatuses(ask))),
        );
        if !asks.is_empty() {
            let _ = self.carry_out(asks);
        }
    }

    fn sync_wsl(&mut self) {
        let asks: Vec<_> = self
            .application
            .take_wsl_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Wsl(ask)))
            .collect();
        if !asks.is_empty() {
            let _ = self.carry_out(asks);
        }
    }

    /// Asks for a frame where the moment the line above the composer was
    /// to change has passed on the wall clock with its wakeup still asleep,
    /// as across a suspend, which a monotonic sleep does not follow. It runs
    /// before the frame is drawn, so whatever event woke the loop, even one
    /// that draws nothing itself, is followed by the line as it now stands.
    ///
    /// It asks for one too where the moment armed is no longer the one wanted
    /// — the wall clock stepped back out of the final stretch, or a Turn moved
    /// the lapse — since the line on screen may no longer be true.
    fn redraw_passed_composer_top_change(&mut self) {
        let Some(armed) = self.composer_top_change.as_ref().map(|(moment, _)| *moment) else {
            return;
        };
        if self.application.has_passed_on_session_clock(armed)
            || self
                .application
                .presentation_change_due()
                .map(|(moment, _)| moment)
                != Some(armed)
        {
            self.needs_redraw = true;
        }
    }

    /// Keeps exactly one wakeup for the next moment the line above the open
    /// Session's composer changes, while that is still ahead and the frame
    /// just drawn laid the line out, and none once nothing will change of its
    /// own accord. It runs after the frame, which records what it laid out.
    /// Every sync sets the wakeup's deadline afresh from the wall clock, since
    /// a monotonic sleep armed before a suspend is late by the suspend's
    /// length: any event after a resume puts it right. A Turn that moves the
    /// lapse moves the wakeup with it, so the countdown starts afresh.
    fn sync_composer_top_change(&mut self) {
        let Some((moment, wait)) = self.application.presentation_change_due() else {
            self.composer_top_change = None;
            return;
        };
        // A wait past what the monotonic clock holds sleeps as long as
        // tokio's own `sleep` saturates to, rather than overflowing.
        let now = tokio::time::Instant::now();
        let deadline = now.checked_add(wait).unwrap_or_else(|| now + FAR_FUTURE);
        match &mut self.composer_top_change {
            Some((armed, wakeup)) => {
                *armed = moment;
                wakeup.as_mut().reset(deadline);
            }
            None => {
                self.composer_top_change =
                    Some((moment, Box::pin(tokio::time::sleep_until(deadline))));
            }
        }
    }

    /// Draws the line above the composer as it stands now on the wall clock,
    /// once the moment it was to change has passed or is no longer the one
    /// wanted; a wakeup that came before it, the wall clock lagging the
    /// monotonic one, draws nothing, and the next sync waits again for what
    /// is left.
    fn wake_for_composer_top_change(&mut self) -> ControlFlow<Exit> {
        self.redraw_passed_composer_top_change();
        self.composer_top_change = None;
        ControlFlow::Continue(())
    }

    /// Hands the Application one event the runtime handed out with `ticket`,
    /// and the runtime what it came to, answering that ticket.
    fn receive(&mut self, ticket: Option<Ticket>, event: TuiEvent) -> Result<ControlFlow<Exit>> {
        let mut asks = Vec::new();
        let mut exit = Exit::Now;
        match event {
            Event::Runtime(event) => self.receive_runtime(event, &mut asks, &mut exit)?,
            Event::Thumbnail {
                request,
                attachment_id,
                at,
                drawable,
            } => {
                self.needs_redraw = true;
                let cell_size = at.cell_size;
                let answer = match drawable {
                    Some(thumbnail) => ApplicationEvent::AttachmentThumbnail {
                        request,
                        attachment_id,
                        cell_size,
                        thumbnail,
                    },
                    None => ApplicationEvent::AttachmentThumbnailFailed {
                        request,
                        attachment_id,
                        cell_size,
                    },
                };
                let transition = self.application.handle_event(answer)?;
                self.asks_for(transition, &mut asks);
            }
            Event::Own(answer) => self.receive_own(answer, &mut asks)?,
        }
        let state = &mut self.application.state;
        if let Some(draft) = state.connect_overlay.details()
            && state.model.take_invite_resume(draft.name, draft.ways)
            && let Some((request, prepare)) = state.connect_overlay.retry_prepare()
        {
            self.asks_for(
                ApplicationTransition::PrepareInvite { request, prepare },
                &mut asks,
            );
        }
        if let Some(request) = self.application.state.model.take_relay_request() {
            asks.push(Ask::Runtime(RuntimeRequest::RelayEntries(request)));
        }
        let whereabouts = whereabouts_of(&self.application);
        let reply = match ticket {
            Some(ticket) => Reply::answering(ticket, whereabouts, asks),
            None => Reply::asking(whereabouts, asks),
        };
        Ok(match self.runtime.carry_out(reply) {
            ControlFlow::Continue(()) => ControlFlow::Continue(()),
            ControlFlow::Break(()) => ControlFlow::Break(exit),
        })
    }

    /// Hands the Application `event`, and asks what its transition asks,
    /// along with anything the model queued to ask again (such as reattaching
    /// a waiting Remote Session once its Remote answers).
    fn apply(&mut self, event: ApplicationEvent, asks: &mut Vec<TuiAsk>) -> Result<()> {
        let transition = self.application.handle_event(event)?;
        self.asks_for(transition, asks);
        for again in self.application.take_asked_again() {
            self.asks_for(again, asks);
        }
        Ok(())
    }

    fn relay_request(
        &mut self,
        caller: crate::tui::RelayRequest,
        operation: shaman_client_model::relays::Operation,
        asks: &mut Vec<TuiAsk>,
    ) {
        let model = &mut self.application.state.model;
        model.ask_relay(operation, caller.0);
        if let Some(request) = model.take_relay_request() {
            asks.push(Ask::Runtime(RuntimeRequest::RelayEntries(request)));
        }
    }

    fn receive_runtime(
        &mut self,
        event: RuntimeEvent,
        asks: &mut Vec<TuiAsk>,
        exit: &mut Exit,
    ) -> Result<()> {
        match event {
            RuntimeEvent::Lifecycle(event) => self.receive_lifecycle(event, asks, exit)?,
            RuntimeEvent::Catalog { origin, event } => {
                self.receive_origin_catalog(origin, event, asks)?;
            }
            // The stream is finished, or its Remote is; either way what it
            // said lands as the catalog's news would, and is drawn.
            RuntimeEvent::SessionStreamFailed { origin, event } => {
                self.needs_redraw = true;
                self.receive_origin_catalog(origin, event, asks)?;
            }
            RuntimeEvent::Session(event) => {
                self.needs_redraw = true;
                match self
                    .application
                    .handle_event(ApplicationEvent::Session(event))?
                {
                    transition @ (ApplicationTransition::Continue
                    | ApplicationTransition::ViewSession(_)) => {
                        self.asks_for(transition, asks);
                    }
                    other => unreachable!(
                        "an open session event only continues or reports viewed: {other:?}"
                    ),
                }
            }
            // Re-established for the Session still open, leaving any attempt
            // already in flight to finish rather than restarting.
            RuntimeEvent::SessionStreamEnded => {
                self.needs_redraw = true;
                if let ApplicationTransition::SubscribeSession(reference) = self
                    .application
                    .handle_event(ApplicationEvent::SessionSubscriptionEnded)?
                {
                    asks.push(Ask::Runtime(RuntimeRequest::Subscribe(reference)));
                }
            }
            RuntimeEvent::SubagentTree { through, event } => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::SubagentTree { through, event }, asks)?;
            }
            RuntimeEvent::PromptAdmitted { session, prompt_id } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::PromptAdmissionSucceeded {
                        session,
                        prompt_id,
                    })?;
            }
            RuntimeEvent::PromptAdmissionFailed {
                session,
                prompt_id,
                error,
            } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::PromptAdmissionFailed {
                        session,
                        prompt_id,
                        error,
                    })?;
            }
            RuntimeEvent::SessionCreated(snapshot) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::SessionCreated(*snapshot), asks)?;
            }
            RuntimeEvent::SessionCreationFailed {
                attempt,
                prompt_id,
                code,
                error,
            } => {
                self.needs_redraw = true;
                self.application
                    .handle_session_creation_failed(attempt, prompt_id, code, error)?;
            }
            RuntimeEvent::CheckoutPrepared {
                attempt,
                prompt_id,
                result,
            } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::CheckoutPrepared {
                        attempt_id: super::state::preparation_attempt_id(attempt),
                        prompt_id,
                        result: *result,
                    },
                    asks,
                )?;
            }
            RuntimeEvent::CheckoutPreparationFailed {
                attempt,
                prompt_id,
                failure,
            } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::CheckoutPreparationFailed {
                        attempt_id: super::state::preparation_attempt_id(attempt),
                        prompt_id,
                        failure,
                    })?;
            }
            RuntimeEvent::SessionAttached {
                reference,
                snapshot,
            } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::OriginSessionAttached {
                        reference,
                        snapshot: *snapshot,
                    },
                    asks,
                )?;
            }
            RuntimeEvent::SessionAttachFailed { reference, failure } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::OriginSessionAttachFailed { reference, failure },
                    asks,
                )?;
            }
            // A Sidebar catching up with a change it had already taken in
            // place is answered with the listing it is already drawing, and a
            // straggler lands nowhere at all. Neither is worth a frame to an
            // idle TUI (ADR 0007).
            RuntimeEvent::SessionsListed { request, sessions } => {
                self.needs_redraw |= self
                    .application
                    .listing_moves_the_frame(&request, &sessions);
                self.application
                    .handle_event(ApplicationEvent::SessionsListed { request, sessions })?;
            }
            RuntimeEvent::SessionListingFailed { request, error } => {
                self.needs_redraw |= self.application.awaits_listing(&request);
                self.application
                    .handle_event(ApplicationEvent::SessionListingFailed { request, error })?;
            }
            RuntimeEvent::WorkspacesListed { request, listing } => {
                self.needs_redraw |= self.application.awaits_workspace_listing(&request);
                self.application
                    .handle_event(ApplicationEvent::WorkspacesListed { request, listing })?;
            }
            RuntimeEvent::WorkspaceListingFailed { request, error } => {
                self.needs_redraw |= self.application.awaits_workspace_listing(&request);
                self.application
                    .handle_event(ApplicationEvent::WorkspaceListingFailed { request, error })?;
            }
            RuntimeEvent::SkillsListed { request, catalog } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::SkillsListed { request, catalog })?;
            }
            RuntimeEvent::SkillListingFailed { request, error } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::SkillListingFailed { request, error })?;
            }
            RuntimeEvent::WorkspaceResolved {
                outlook,
                surface,
                request_id,
                result,
            } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::WorkspaceResolved {
                        outlook,
                        surface,
                        request_id,
                        result,
                    },
                    asks,
                )?;
            }
            RuntimeEvent::DirectoryListed { listing_id, result } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::DirectoryListed { listing_id, result },
                    asks,
                )?;
            }
            RuntimeEvent::WorkspaceDescriptionSaved {
                origin,
                workspace_id,
            } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::WorkspaceDescriptionSaved {
                        origin,
                        workspace_id,
                    })?;
            }
            RuntimeEvent::WorkspaceDescriptionSetFailed {
                origin,
                workspace_id,
                error,
            } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::WorkspaceDescriptionSetFailed {
                        origin,
                        workspace_id,
                        error,
                    })?;
            }
            RuntimeEvent::CheckoutRemoval { request_id, result } => {
                self.needs_redraw = true;
                let result = result.map(|outcome| *outcome);
                self.application
                    .handle_event(ApplicationEvent::CheckoutRemoval { request_id, result })?;
            }
            RuntimeEvent::LandingAgentSelectionConfirmed(selection) => {
                self.needs_redraw = true;
                let transition = self
                    .application
                    .handle_event(ApplicationEvent::LandingAgentSelectionConfirmed(selection))?;
                flush_landing_agent_selection(transition, asks);
            }
            RuntimeEvent::LandingAgentSelectionConfirmationFailed(error) => {
                self.needs_redraw = true;
                let transition = self.application.handle_event(
                    ApplicationEvent::LandingAgentSelectionConfirmationFailed(error),
                )?;
                flush_landing_agent_selection(transition, asks);
            }
            RuntimeEvent::AgentSelectionUpdated {
                operation_id,
                selection,
            } => {
                self.needs_redraw = true;
                let transition =
                    self.application
                        .handle_event(ApplicationEvent::AgentSelectionUpdated {
                            operation_id,
                            selection,
                        })?;
                flush_agent_selection(transition, asks);
            }
            RuntimeEvent::AgentSelectionUpdateFailed {
                operation_id,
                error,
            } => {
                self.needs_redraw = true;
                let transition = self.application.handle_event(
                    ApplicationEvent::AgentSelectionUpdateFailed {
                        operation_id,
                        error,
                    },
                )?;
                flush_agent_selection(transition, asks);
            }
            RuntimeEvent::SessionMoved { session, outcome } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::SessionMoved {
                        session,
                        outcome: *outcome,
                    })?;
            }
            RuntimeEvent::SessionMoveFailed { session, error } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::SessionMoveFailed { session, error })?;
            }
            // Only the Client that settled the Session starts a new one, and
            // only where its main view is still on it, open or on its way,
            // as the model reads it. The TUI's way to a new Session carries
            // surfaces of its own beside the model's, so it begins one as the
            // reader would.
            RuntimeEvent::SessionSettled { session } => {
                if self.application.state.model.leaves_on_settlement(&session) {
                    self.needs_redraw = true;
                    self.apply(
                        ApplicationEvent::Command(CommandId::InvokeSemantic(
                            SemanticCommandId::SessionNew,
                        )),
                        asks,
                    )?;
                }
            }
            RuntimeEvent::PromptCancelFailed {
                session,
                prompt_id,
                error,
            } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::PromptCancelFailed {
                        session,
                        prompt_id,
                        error,
                    })?;
            }
            RuntimeEvent::SessionOperationFailed { asked_from, error } => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::SessionOperationFailed { asked_from, error })?;
            }
            RuntimeEvent::ClipboardRead { paste, read } => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::ClipboardRead { paste, read }, asks)?;
            }
            RuntimeEvent::AttachmentUploaded { paste, descriptor } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::AttachmentUploaded { paste, descriptor },
                    asks,
                )?;
            }
            RuntimeEvent::AttachmentUploadFailed { paste, reason } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::AttachmentUploadFailed { paste, reason },
                    asks,
                )?;
            }
            RuntimeEvent::AttachmentsChecked { check, result } => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::AttachmentsChecked { check, result }, asks)?;
            }
            RuntimeEvent::ContextBreakdownRead { request_id, result } => {
                self.needs_redraw = true;
                self.apply(
                    ApplicationEvent::ContextBreakdownRead { request_id, result },
                    asks,
                )?;
            }
            // The TUI shows a File Change's paths alone and never asks for its diffs.
            RuntimeEvent::FileChangeDiffsRead { .. } => {}
            RuntimeEvent::ApprovalSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
            } => {
                self.needs_redraw = true;
                let session = self.application.resolve_reference(&session);
                self.application
                    .handle_event(ApplicationEvent::ApprovalSubmissionReconciled {
                        session,
                        id,
                        snapshot: snapshot.map(|snapshot| *snapshot),
                        error,
                    })?;
            }
            RuntimeEvent::QuestionnaireSubmissionReconciled {
                session,
                id,
                snapshot,
                error,
            } => {
                self.needs_redraw = true;
                let session = self.application.resolve_reference(&session);
                self.application.handle_event(
                    ApplicationEvent::QuestionnaireSubmissionReconciled {
                        session,
                        id,
                        snapshot: snapshot.map(|snapshot| *snapshot),
                        error,
                    },
                )?;
            }
            RuntimeEvent::Update(answer) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::Update(answer), asks)?;
            }
            RuntimeEvent::RemoteEdit(answer) => {
                self.application.finish_remote_edit(answer);
                self.needs_redraw = true;
            }
            RuntimeEvent::Discovery(request, answer) => {
                self.apply(ApplicationEvent::Discovery(request, answer), asks)?;
                self.needs_redraw = true;
            }
            RuntimeEvent::RelayEntries(answer) => {
                self.needs_redraw = true;
                use shaman_client_model::relays::Outcome;
                if let Some((caller, outcome)) =
                    self.application.state.model.take_relay_answer(answer)
                {
                    let request = crate::tui::RelayRequest(caller);
                    let event = match outcome {
                        Outcome::Login(reply) => {
                            use shaman_protocol::RelayLoginStanding;
                            if let Some(list) = reply.refreshed {
                                self.application.state.receive_relays(list);
                            }
                            match reply.result {
                                Ok(
                                    RelayLoginStanding::Begun { login }
                                    | RelayLoginStanding::UnderWay { login },
                                ) => ApplicationEvent::RelayLoginBegun { request, login },
                                Ok(RelayLoginStanding::Standing { relay }) => {
                                    ApplicationEvent::RelayLoginStands { request, relay }
                                }
                                Err(error) => ApplicationEvent::RelayLoginNotBegun {
                                    request,
                                    address: reply.address,
                                    error,
                                    identity_problem: reply.problem,
                                },
                            }
                        }
                        Outcome::Followed { result, refreshed } => {
                            if let Some(list) = refreshed {
                                self.application.state.receive_relays(list);
                            }
                            match result {
                                Ok(login) => ApplicationEvent::RelayLoginSettled { request, login },
                                Err(error) => ApplicationEvent::RelayLoginLost { request, error },
                            }
                        }
                        Outcome::List(Ok(listing)) => {
                            ApplicationEvent::RelaysListed { request, listing }
                        }
                        Outcome::List(Err(error)) => {
                            ApplicationEvent::RelayListingFailed { request, error }
                        }

                        Outcome::Added(Ok(relay), _) => ApplicationEvent::RelayAdded {
                            request,
                            relay: *relay,
                        },
                        Outcome::Added(Err(error), _) => {
                            ApplicationEvent::RelayAdditionFailed { request, error }
                        }
                        Outcome::Served(result, refreshed) => {
                            if let Some(list) = refreshed {
                                self.application.state.receive_relays(list);
                            }
                            match result {
                                Ok(relay) => ApplicationEvent::RelayServeThroughSet {
                                    request,
                                    relay: *relay,
                                },
                                Err(error) => {
                                    ApplicationEvent::RelayServeThroughFailed { request, error }
                                }
                            }
                        }
                        Outcome::Removed(result) => {
                            ApplicationEvent::RelayRemoved { request, result }
                        }
                    };
                    self.needs_redraw = true;
                    self.apply(event, asks)?;
                    self.retries_waiting_on_relays(asks);
                }
            }
            RuntimeEvent::PairingFinished(_, id, result) => {
                let state = &mut self.application.state;
                if !state.model.finish_pairing(id, result.as_ref().as_ref()) {
                    return Ok(());
                }
                self.needs_redraw = true;
                if let Some((_, request)) = state
                    .connect_overlay
                    .confirmation
                    .take()
                    .filter(|(expected, _)| *expected == id)
                {
                    let event = match *result {
                        Ok(crate::protocol::InviteCompletion::Saved(remote)) => {
                            ApplicationEvent::RemoteRedeemed { request, remote }
                        }
                        Ok(crate::protocol::InviteCompletion::RetrySaving(_)) => {
                            ApplicationEvent::InviteRedemptionFailed {
                                request,
                                error: shaman_client_model::invite::UNSAVED.into(),
                                login_needed_at: None,
                                identity_problem: None,
                            }
                        }
                        Err(error)
                            if error.code
                                == crate::protocol::SessionErrorCode::PairingOutcomeUnknown =>
                        {
                            state.connect_overlay.pairing_uncertain(request);
                            return Ok(());
                        }
                        Err(error) => ApplicationEvent::InviteRedemptionFailed {
                            request,
                            login_needed_at: error
                                .unreachable
                                .as_ref()
                                .and_then(|why| why.relay_login_needed())
                                .map(str::to_owned),
                            identity_problem: error.identity_problem,
                            error: error.message,
                        },
                    };
                    self.apply(event, asks)?;
                }
            }
            RuntimeEvent::InviteVerification(answer) => {
                let state = &mut self.application.state;
                if let Some(result) = state.model.receive_verification(answer) {
                    self.needs_redraw = true;
                    if let Some((request, _)) = state.connect_overlay.preparing() {
                        match result {
                            Ok(prepared) => self.apply(
                                ApplicationEvent::InvitePrepared { request, prepared },
                                asks,
                            )?,
                            Err(error) => self.apply(
                                ApplicationEvent::InvitePrepareFailed { request, error },
                                asks,
                            )?,
                        }
                    } else if let Err(error) = result {
                        state.connect_overlay.expire_review(error)
                    }
                }
            }
            RuntimeEvent::Identity(answer) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::IdentityAnswer(answer), asks)?;
            }
            RuntimeEvent::Wsl(answer) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::Wsl(answer), asks)?;
            }
            RuntimeEvent::Forge(answer) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::Forge(answer), asks)?;
            }
            // A terminal links a Forge's images rather than drawing them.
            RuntimeEvent::ForgeMediaFetched { .. } => {}
            RuntimeEvent::VisualStillFetched { request, result } => {
                let Some(target) = self.application.visual_still_decode_target(request) else {
                    return Ok(());
                };
                match result {
                    Ok(bytes) => asks.push(Ask::Own(TuiRequest::DecodeVisualStill {
                        request,
                        bytes,
                        target,
                    })),
                    Err(failure) => {
                        self.needs_redraw = true;
                        self.apply(
                            ApplicationEvent::VisualStillFailed { request, failure },
                            asks,
                        )?;
                    }
                }
            }
            // A terminal renders visual stills rather than interactive HTML documents.
            RuntimeEvent::VisualDocumentFetched { .. } => {}
            RuntimeEvent::VisualExportFetched { request, result } => {
                let Some(destination) = self.application.take_pending_visual_export(request) else {
                    return Ok(());
                };
                match result {
                    Ok(bytes) => asks.push(Ask::Own(TuiRequest::SaveVisualExport {
                        destination,
                        bytes,
                    })),
                    Err(failure) => {
                        self.needs_redraw = true;
                        self.apply(
                            ApplicationEvent::VisualExportFinished {
                                outcome: Err(failure.message().to_owned()),
                            },
                            asks,
                        )?;
                    }
                }
            }
            RuntimeEvent::Issues(answer) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::Issues(*answer), asks)?;
            }
            RuntimeEvent::Work(answer) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::Work(*answer), asks)?;
            }
            RuntimeEvent::PullRequestStatuses(answer) => {
                self.needs_redraw = true;
                self.apply(ApplicationEvent::PullRequestStatuses(*answer), asks)?;
            }
            RuntimeEvent::UsageMetricsRead { request_id, result } => {
                self.needs_redraw = true;
                let result = result.map(|report| *report);
                self.apply(
                    ApplicationEvent::UsageMetricsRead { request_id, result },
                    asks,
                )?;
            }
            RuntimeEvent::InsightsRead { request_id, result } => {
                self.needs_redraw = true;
                let result = result.map(|report| *report);
                self.apply(ApplicationEvent::InsightsRead { request_id, result }, asks)?;
            }
            RuntimeEvent::ReconnectingElapsed(outlook) => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::ReconnectingElapsed(outlook))?;
            }
            RuntimeEvent::GraceElapsed(outlook) => {
                self.needs_redraw = true;
                self.application
                    .handle_event(ApplicationEvent::ReconnectGraceElapsed(outlook))?;
            }
            RuntimeEvent::OpeningLoadingDelayElapsed => {
                self.needs_redraw = true;
                let transition = self
                    .application
                    .handle_event(ApplicationEvent::OpeningLoadingDelayElapsed)
                    .expect("the opening loading delay is presentation-only");
                debug_assert_eq!(transition, ApplicationTransition::Continue);
            }
            // The frame reads Loading off the presentation clock, so the
            // wakeup only has to draw it.
            RuntimeEvent::TreeLoadingDelayElapsed => self.needs_redraw = true,
            RuntimeEvent::NotificationHoldElapsed
            | RuntimeEvent::ModelsListed { .. }
            | RuntimeEvent::ModelsRefreshed { .. }
            | RuntimeEvent::ModelListingFailed { .. }
            | RuntimeEvent::ApprovalPostureUpdated { .. }
            | RuntimeEvent::ApprovalPostureUpdateFailed { .. }
            | RuntimeEvent::SettingMutated { .. }
            | RuntimeEvent::SettingMutationFailed { .. }
            | RuntimeEvent::TitleProposalOffered { .. }
            | RuntimeEvent::TitleProposed { .. }
            | RuntimeEvent::SessionTitleSaved { .. }
            | RuntimeEvent::SessionTitleSetFailed { .. }
            | RuntimeEvent::SessionDeleted { .. }
            | RuntimeEvent::SessionDeletionFailed { .. }
            | RuntimeEvent::SessionIconSet { .. }
            | RuntimeEvent::SessionIconSetFailed { .. }
            | RuntimeEvent::WorkspaceIconSet { .. }
            | RuntimeEvent::WorkspaceIconSetFailed { .. } => {}
            RuntimeEvent::Tick => {
                self.needs_redraw = true;
                let transition = self
                    .application
                    .handle_event(ApplicationEvent::SpinnerTick)
                    .expect("a presentation tick is infallible");
                debug_assert_eq!(transition, ApplicationTransition::Continue);
            }
        }
        Ok(())
    }

    fn receive_lifecycle(
        &mut self,
        event: crate::managed_client::ManagedEvent,
        asks: &mut Vec<TuiAsk>,
        exit: &mut Exit,
    ) -> Result<()> {
        if event.is_drawn_on_arrival() {
            self.needs_redraw = true;
        }
        let transition = self
            .application
            .handle_event(ApplicationEvent::Managed(event))?;
        self.retries_waiting_on_relays(asks);
        match transition {
            // The shutdown state is worth one last frame before the screen goes.
            ApplicationTransition::Exit => {
                *exit = Exit::AfterFinalFrame;
                asks.push(Ask::Exit);
                return Ok(());
            }
            // Connecting resolves the exact launch context on its owning
            // Server before subsequent Workspace filters use its identity;
            // effective settings decide whether the Sidebar opens, and an
            // open Sidebar asks for the Sessions it lists.
            transition @ (ApplicationTransition::Continue
            | ApplicationTransition::SessionEnded
            | ApplicationTransition::ResolveWorkspace { .. }
            | ApplicationTransition::ListSessions(_)
            | ApplicationTransition::ReconcileCatalogOrigins { .. }
            | ApplicationTransition::ListEverywhereRemotes(_)
            // The Remotes listed anew may have taken away, or renamed, the
            // one the Outlook was turned toward.
            | ApplicationTransition::TurnOutlook { .. }
            | ApplicationTransition::TurnOutlookAndResolveWorkspace { .. }
            | ApplicationTransition::TurnOutlookAndViewAndAttach { .. }
            | ApplicationTransition::FollowRenamedSession { .. }) => {
                self.asks_for(transition, asks);
            }
            ApplicationTransition::RetryCatalogOrigin(_) => {
                unreachable!("managed events cannot explicitly retry a remote")
            }
            other => unreachable!("managed events issue no other session command: {other:?}"),
        }
        // A Server answering asks again what its loss cut off, a Worktree
        // preparation and the route's attach, beside the transition it
        // answered, which may have ended the open Session.
        for again in self.application.take_asked_again() {
            self.asks_for(again, asks);
        }
        // The transition carries at most one Session command, and the Sidebar
        // can ask to catch up on an event that already produced another one.
        let pending = self.application.take_session_listing_transition();
        self.asks_for(pending, asks);
        if self.application.session_id().is_none() {
            asks.push(Ask::Runtime(RuntimeRequest::Detach));
        }
        Ok(())
    }

    fn receive_origin_catalog(
        &mut self,
        origin: crate::protocol::Outlook,
        event: crate::managed_client::ManagedEvent,
        asks: &mut Vec<TuiAsk>,
    ) -> Result<()> {
        if !self.application.accepts_catalog_event(&origin, &event) {
            return Ok(());
        }
        self.needs_redraw |= event.is_drawn_on_arrival();
        self.apply(
            ApplicationEvent::OriginCatalog {
                outlook: origin,
                event,
            },
            asks,
        )
    }

    fn receive_own(&mut self, answer: TuiAnswer, asks: &mut Vec<TuiAsk>) -> Result<()> {
        match answer {
            TuiAnswer::Submission(result) => self.receive_submission(result, asks),
            TuiAnswer::Pairing(result) => self.receive_pairing_result(result, asks),
            TuiAnswer::Models(result) => self.receive_model_listing(result),
            TuiAnswer::Relay(answer) => {
                self.needs_redraw = true;
                self.apply(answer, asks)?;
                self.retries_waiting_on_relays(asks);
                Ok(())
            }
            TuiAnswer::Renamed(answer)
            | TuiAnswer::Providers(answer)
            | TuiAnswer::Identity(answer)
            | TuiAnswer::VisualStill(answer)
            | TuiAnswer::VisualExport(answer) => {
                self.needs_redraw = true;
                self.apply(answer, asks)
            }
        }
    }

    fn receive_submission(
        &mut self,
        submission: OwnSubmissionResult,
        asks: &mut Vec<TuiAsk>,
    ) -> Result<()> {
        self.needs_redraw = true;
        match submission {
            OwnSubmissionResult::QuestionnaireReconciled {
                session,
                id,
                snapshot,
                error,
            } => {
                let session = self.application.resolve_reference(&session);
                self.application.handle_event(
                    ApplicationEvent::QuestionnaireSubmissionReconciled {
                        session,
                        id,
                        snapshot: snapshot.map(|snapshot| *snapshot),
                        error,
                    },
                )?;
            }
            OwnSubmissionResult::OperationSucceeded => {}
            OwnSubmissionResult::OperationFailed {
                session,
                asked_from,
                error,
            } => {
                let session = self.application.resolve_reference(&session);
                if self.application.outlook() != &session.origin {
                    return Ok(());
                }
                let asked_from = asked_from
                    .as_ref()
                    .map(|reference| self.application.resolve_reference(reference));
                self.application
                    .handle_event(ApplicationEvent::SessionOperationFailed { asked_from, error })?;
            }
            OwnSubmissionResult::SessionDeletionFailed { session, error } => {
                let session = self.application.resolve_reference(&session);
                if self.application.outlook() != &session.origin {
                    return Ok(());
                }
                self.application
                    .handle_event(ApplicationEvent::SessionDeletionFailed {
                        reference: session,
                        error,
                    })?;
            }
            // A pin landing may finish Onboarding, which marks the Server.
            OwnSubmissionResult::SettingMutated { request } => {
                self.apply(ApplicationEvent::SettingMutated { request }, asks)?;
            }
            OwnSubmissionResult::SettingMutationFailed { request, error } => {
                self.application
                    .handle_event(ApplicationEvent::SettingMutationFailed { request, error })?;
            }
            OwnSubmissionResult::WorkspaceIconSetFailed { origin, error } => {
                let origin = self.application.resolve_origin(&origin);
                if self.application.outlook() != &origin {
                    return Ok(());
                }
                // A Workspace's Icon is no Session's, so whichever is open says so.
                let asked_from = self.application.session_reference();
                self.application
                    .handle_event(ApplicationEvent::SessionOperationFailed { asked_from, error })?;
            }
        }
        Ok(())
    }

    fn receive_model_listing(&mut self, result: ModelPickerResult) -> Result<()> {
        self.needs_redraw = true;
        let resolved_outlook = {
            let request = match &result {
                ModelPickerResult::Listed { request, .. }
                | ModelPickerResult::Refreshed { request, .. }
                | ModelPickerResult::Failed { request, .. } => request,
            };
            self.application.resolve_origin(request.outlook())
        };
        if &resolved_outlook != self.application.outlook() {
            return Ok(());
        }
        match result {
            ModelPickerResult::Listed { request, catalog } => {
                let request = request.with_outlook(resolved_outlook);
                self.application
                    .handle_event(ApplicationEvent::ModelsListed { request, catalog })?;
            }
            ModelPickerResult::Refreshed { request, catalog } => {
                let request = request.with_outlook(resolved_outlook);
                self.application
                    .handle_event(ApplicationEvent::ModelsRefreshed { request, catalog })?;
            }
            ModelPickerResult::Failed { request, error } => {
                let request = request.with_outlook(resolved_outlook);
                self.application
                    .handle_event(ApplicationEvent::ModelListingFailed { request, error })?;
            }
        }
        Ok(())
    }

    fn receive_pairing_result(
        &mut self,
        result: PairingResult,
        asks: &mut Vec<TuiAsk>,
    ) -> Result<()> {
        self.needs_redraw |= match &result {
            PairingResult::EverywhereRemotesListed { request, .. }
            | PairingResult::EverywhereRemoteListingFailed { request, .. } => {
                self.application.accepts_everywhere_remotes(*request)
            }
            _ => true,
        };
        let event = match result {
            PairingResult::Prepared {
                request,
                candidates,
                addresses_unavailable,
            } => ApplicationEvent::ServingPrepared {
                request,
                candidates,
                addresses_unavailable,
            },
            PairingResult::PreparationFailed {
                request,
                error,
                identity_problem,
            } => ApplicationEvent::ServingPreparationFailed {
                request,
                error,
                identity_problem,
            },
            PairingResult::InviteIssued { request, invite } => {
                ApplicationEvent::InviteIssued { request, invite }
            }
            PairingResult::InviteIssuanceFailed { request, error } => {
                ApplicationEvent::InviteIssuanceFailed { request, error }
            }
            PairingResult::Peers(answer) => ApplicationEvent::Peers(answer),
            PairingResult::RemotesListed(remotes) => ApplicationEvent::RemotesListed(remotes),
            PairingResult::RemoteListingFailed(error) => {
                ApplicationEvent::RemoteListingFailed(error)
            }
            PairingResult::EverywhereRemotesListed { request, remotes } => {
                ApplicationEvent::EverywhereRemotesListed { request, remotes }
            }
            PairingResult::EverywhereRemoteListingFailed { request, error } => {
                ApplicationEvent::EverywhereRemoteListingFailed { request, error }
            }
            PairingResult::InteractiveDesktopUpdated { owner_id, state } => {
                ApplicationEvent::InteractiveDesktopUpdated { owner_id, state }
            }
            PairingResult::InteractiveDesktopOpenFailed { owner_id, error } => {
                ApplicationEvent::InteractiveDesktopOpenFailed { owner_id, error }
            }
            PairingResult::InteractiveDesktopCodeAnswered { owner_id, answer } => {
                ApplicationEvent::InteractiveDesktopCodeAnswered { owner_id, answer }
            }
            PairingResult::InteractiveDesktopCancelAnswered { owner_id, answer } => {
                ApplicationEvent::InteractiveDesktopCancelAnswered { owner_id, answer }
            }
            PairingResult::InteractiveLaptopUpdated { owner_id, state } => {
                ApplicationEvent::InteractiveLaptopUpdated { owner_id, state }
            }
            PairingResult::InteractiveLaptopStartFailed { owner_id, error } => {
                ApplicationEvent::InteractiveLaptopStartFailed { owner_id, error }
            }
            PairingResult::InteractiveLaptopCodeAnswered { owner_id, answer } => {
                ApplicationEvent::InteractiveLaptopCodeAnswered { owner_id, answer }
            }
            PairingResult::InvitePreviewed {
                request,
                invite,
                preview,
            } => ApplicationEvent::InvitePreviewed {
                request,
                invite,
                preview,
            },
            PairingResult::InvitePreviewFailed {
                request,
                invite,
                error,
            } => ApplicationEvent::InvitePreviewFailed {
                request,
                invite,
                error,
            },
            PairingResult::RemoteProbed { id, result } => {
                let Some(name) = self
                    .application
                    .client_model()
                    .access_reading()
                    .check_target(id)
                    .map(str::to_owned)
                else {
                    return Ok(());
                };
                ApplicationEvent::RemoteProbed { name, result }
            }
            PairingResult::RemoteConnectivityUpdated(snapshots) => {
                ApplicationEvent::RemoteConnectivityUpdated(snapshots)
            }
            PairingResult::IncomingConnectivity(snapshot) => {
                ApplicationEvent::IncomingConnectivity(snapshot)
            }
            PairingResult::ServingStandingRead(standing) => {
                ApplicationEvent::ServingStandingRead(standing)
            }
        };
        self.apply(event, asks)
    }
}

/// Where the Application stands, as the runtime reads its Servers' answers.
fn whereabouts_of(application: &Application) -> Whereabouts {
    Whereabouts {
        outlook: application.outlook().clone(),
        session: application.session_reference(),
        held_posture: application.held_posture(),
    }
}

/// Asks for the follow-up when settling one Agent Selection operation
/// released a coalesced newer selection.
fn flush_agent_selection(transition: ApplicationTransition, asks: &mut Vec<TuiAsk>) {
    if let ApplicationTransition::UpdateAgentSelection { session, request } = transition {
        asks.push(Ask::Model(ClientTransition::UpdateAgentSelection {
            session,
            request,
        }));
    }
}

fn flush_landing_agent_selection(transition: ApplicationTransition, asks: &mut Vec<TuiAsk>) {
    if let ApplicationTransition::ConfirmLandingAgentSelection(selection) = transition {
        asks.push(Ask::Model(ClientTransition::ConfirmLandingAgentSelection(
            selection,
        )));
    }
}

/// Keeps one wakeup at the caret's next blink, and none where it will not
/// blink. A wakeup armed for an earlier moment than the one now wanted is
/// left to fire: it may already be due, with a blink no frame has drawn yet,
/// and where typing merely put the blink off it costs one frame that changes
/// nothing.
fn sync_caret_blink(
    armed: &mut Option<(Instant, Pin<Box<tokio::time::Sleep>>)>,
    wanted: Option<Instant>,
) {
    let Some(wanted) = wanted else {
        *armed = None;
        return;
    };
    if armed
        .as_ref()
        .is_some_and(|(deadline, _)| *deadline <= wanted)
    {
        return;
    }
    *armed = Some((wanted, Box::pin(tokio::time::sleep_until(wanted.into()))));
}

async fn wait_for_caret_blink(blink: &mut Option<(Instant, Pin<Box<tokio::time::Sleep>>)>) {
    match blink {
        Some((_, blink)) => blink.as_mut().await,
        None => pending().await,
    }
}

/// How far off a wakeup whose wait the monotonic clock cannot hold is set:
/// about thirty years, as tokio's own `sleep` saturates.
const FAR_FUTURE: Duration = Duration::from_secs(86_400 * 365 * 30);

async fn wait_for_composer_top_change(
    change: &mut Option<(
        crate::protocol::SessionTimestamp,
        Pin<Box<tokio::time::Sleep>>,
    )>,
) {
    match change {
        Some((_, wakeup)) => wakeup.as_mut().await,
        None => pending().await,
    }
}

struct TerminalSession {
    terminal: TuiTerminal,
}

/// Enables button and wheel reporting (1000), SGR encoding (1006), and
/// motion while a button is held (1002).
/// Deliberately excludes any-motion tracking (1003), which crossterm's
/// `EnableMouseCapture` turns on: motion tracking floods the input stream with
/// pointer-move events, so [`PointerMotion`] asks for it only while a list on
/// screen follows the pointer.
struct EnableMouseButtonReporting;

impl crossterm::Command for EnableMouseButtonReporting {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str(concat!("\x1b[?1000h", "\x1b[?1006h", "\x1b[?1002h"))
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(windows)]
    fn is_ansi_code_supported(&self) -> bool {
        true
    }
}

/// Turns off everything mouse reporting turned on, any-motion tracking
/// included, whether or not [`PointerMotion`] last left it on.
struct DisableMouseButtonReporting;

impl crossterm::Command for DisableMouseButtonReporting {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str(concat!(
            "\x1b[?1003l",
            "\x1b[?1002l",
            "\x1b[?1006l",
            "\x1b[?1000l"
        ))
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(windows)]
    fn is_ansi_code_supported(&self) -> bool {
        true
    }
}

/// Whether the terminal reports the pointer's every move (1003), which the
/// run loop asks for only while the Application has a list on screen that
/// follows the pointer, so an idle TUI is never woken by the pointer merely
/// passing over it.
#[derive(Debug, Default)]
struct PointerMotion {
    reported: bool,
}

impl PointerMotion {
    /// Asks the terminal for motion reporting, or to stop it, where that is
    /// not already what it does.
    fn follow(&mut self, wanted: bool, output: &mut impl TerminalSink) -> std::io::Result<()> {
        if wanted == self.reported {
            return Ok(());
        }
        output.apply(AnyMotionReporting(wanted))?;
        self.reported = wanted;
        Ok(())
    }
}

/// Turns any-motion tracking (1003) on or off.
///
/// Turning it off asks again for button reporting (1000) and button-motion
/// reporting (1002). Most terminals keep one mouse tracking mode rather than
/// a flag per mode, so resetting 1003 leaves them reporting nothing at all,
/// and the pointer falls back to the terminal's own text selection. A
/// terminal that does keep a flag per mode hears only what it already does.
struct AnyMotionReporting(bool);

impl crossterm::Command for AnyMotionReporting {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str(if self.0 {
            "\x1b[?1003h"
        } else {
            concat!("\x1b[?1003l", "\x1b[?1000h", "\x1b[?1002h")
        })
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(windows)]
    fn is_ansi_code_supported(&self) -> bool {
        true
    }
}

/// Asks for modified-key disambiguation, the first level of the kitty keyboard
/// protocol. This is emitted as VT on every platform because the owned input
/// stream parses the terminal's replies itself.
struct PushModifiedKeyReporting;

impl crossterm::Command for PushModifiedKeyReporting {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str("\x1b[>1u")
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        crossterm::event::PushKeyboardEnhancementFlags(
            crossterm::event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
        )
        .execute_winapi()
    }

    #[cfg(windows)]
    fn is_ansi_code_supported(&self) -> bool {
        true
    }
}

struct PopModifiedKeyReporting;

impl crossterm::Command for PopModifiedKeyReporting {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str("\x1b[<1u")
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        crossterm::event::PopKeyboardEnhancementFlags.execute_winapi()
    }

    #[cfg(windows)]
    fn is_ansi_code_supported(&self) -> bool {
        true
    }
}

/// Subscribes to terminal dark/light notifications (DEC private mode 2031).
/// A supporting terminal reports changes as `CSI ? 997 ; 1|2 n`; terminals
/// that do not know the mode ignore it.
struct EnableTerminalThemeUpdates;

impl crossterm::Command for EnableTerminalThemeUpdates {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str("\x1b[?2031h")
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(windows)]
    fn is_ansi_code_supported(&self) -> bool {
        true
    }
}

struct DisableTerminalThemeUpdates;

impl crossterm::Command for DisableTerminalThemeUpdates {
    fn write_ansi(&self, f: &mut impl std::fmt::Write) -> std::fmt::Result {
        f.write_str("\x1b[?2031l")
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    #[cfg(windows)]
    fn is_ansi_code_supported(&self) -> bool {
        true
    }
}

/// Terminal features are progressive: a terminal that does not implement one
/// ignores its escape sequence. That is not a reason to refuse to draw the TUI,
/// while a terminal that has gone away still is.
fn ignore_unsupported(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => Ok(()),
        result => result,
    }
}

/// The seam every terminal-mode change is written through. Production routes
/// each command through crossterm's `execute!`; tests substitute a sink that
/// records the ANSI rendering so the order can be asserted on every platform.
trait TerminalSink {
    fn apply(&mut self, command: impl crossterm::Command) -> std::io::Result<()>;
}

/// Native copies are best effort: no failure may reach the Application or end
/// the run. Tests substitute a recording sink without opening a display.
trait NativeClipboardSink {
    /// Report Clipboard delivery before attempting the optional primary selection.
    /// A queued sink owns the callback with the corresponding content.
    fn copy(&mut self, content: &ClipboardContent, completed: impl FnOnce(bool) + Send + 'static);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeClipboardTarget {
    Clipboard,
    #[cfg(target_os = "linux")]
    Primary,
}

/// The native writer is injectable so failure reporting can be exercised
/// through the sink without ever accessing a real Clipboard.
struct NativeClipboard<W> {
    write: W,
    failure_reported: bool,
}

impl<W: FnMut(NativeClipboardTarget, &ClipboardContent) -> Result<(), arboard::Error>>
    NativeClipboard<W>
{
    fn new(write: W) -> Self {
        Self {
            write,
            failure_reported: false,
        }
    }
}

impl<W: FnMut(NativeClipboardTarget, &ClipboardContent) -> Result<(), arboard::Error>>
    NativeClipboardSink for NativeClipboard<W>
{
    fn copy(&mut self, content: &ClipboardContent, completed: impl FnOnce(bool) + Send + 'static) {
        let result = (self.write)(NativeClipboardTarget::Clipboard, content);
        let delivered = result.is_ok();
        if let Err(error) = result {
            if self.failure_reported {
                tracing::debug!(%error, "could not write native clipboard");
            } else {
                self.failure_reported = true;
                tracing::warn!(%error, "could not write native clipboard");
            }
        }
        completed(delivered);
        // Clipboard delivery decides success; an unavailable primary selection
        // must not consume the run's first native Clipboard failure warning.
        #[cfg(target_os = "linux")]
        if let Err(error) =
            (self.write)(NativeClipboardTarget::Primary, &content.text.clone().into())
        {
            tracing::debug!(%error, "could not write native primary selection");
        }
    }
}

fn native_clipboard() -> impl NativeClipboardSink {
    // Keep the handle for the whole run: on Linux it owns the copied text.
    // Failed creation leaves it absent, so the next copy retries immediately.
    let mut clipboard = None;
    NativeClipboard::new(move |target, content: &ClipboardContent| {
        let clipboard = match &mut clipboard {
            Some(clipboard) => clipboard,
            slot @ None => slot.insert(arboard::Clipboard::new()?),
        };
        match target {
            NativeClipboardTarget::Clipboard => match &content.html {
                Some(html) => clipboard.set_html(html.as_str(), Some(content.text.as_str())),
                None => clipboard.set_text(content.text.as_str()),
            },
            #[cfg(target_os = "linux")]
            NativeClipboardTarget::Primary => {
                use arboard::{LinuxClipboardKind, SetExtLinux};

                clipboard
                    .set()
                    .clipboard(LinuxClipboardKind::Primary)
                    .text(content.text.as_str())
            }
        }
    })
}

/// OSC 52 asks the terminal to place bytes on its clipboard. The Invite stays
/// drawn after this command, so a terminal that ignores OSC 52 still leaves
/// the reader able to select the same string directly from the screen.
struct CopyToClipboard<'a>(&'a str);

impl crossterm::Command for CopyToClipboard<'_> {
    fn write_ansi(&self, output: &mut impl std::fmt::Write) -> std::fmt::Result {
        write!(output, "\x1b]52;c;{}\x07", STANDARD.encode(self.0))
    }

    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// A copy waiting on its native write before the terminal is asked. Only the
/// current copy may reach the terminal: replacing this receiver cancels older
/// callbacks without retaining an unbounded queue of completions.
struct TerminalCopy {
    result: tokio::sync::oneshot::Receiver<bool>,
    text: String,
    deadline: tokio::time::Instant,
    formatted: bool,
}

impl TerminalCopy {
    /// A plain-text copy reaches both routes. A formatted one asks the terminal
    /// only where native delivery failed: the terminal's text would replace
    /// the formatting just delivered.
    fn wanted(&self, delivered: bool) -> bool {
        !self.formatted || !delivered
    }
}

struct ClipboardDelivery {
    invite: Option<u64>,
    delivered: bool,
    pending: Option<TerminalCopy>,
    timeout: Duration,
}

impl Default for ClipboardDelivery {
    fn default() -> Self {
        Self {
            pending: None,
            invite: None,
            delivered: false,
            timeout: Duration::from_millis(250),
        }
    }
}

impl ClipboardDelivery {
    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Starts the native write and leaves the terminal for `terminal_copy` or
    /// `finish`, once that write has settled: the terminal's Clipboard can be
    /// the machine's own, and asking for it while the native write is under
    /// way takes it from under that write.
    fn copy(&mut self, native: &mut impl NativeClipboardSink, content: &ClipboardContent) {
        self.pending = None;
        let (completed, result) = tokio::sync::oneshot::channel();
        let deadline = tokio::time::Instant::now() + self.timeout;
        native.copy(content, move |delivered| {
            let _ = completed.send(delivered);
        });
        self.pending = Some(TerminalCopy {
            result,
            text: content.text.clone(),
            deadline,
            formatted: content.html.is_some(),
        });
    }

    /// Called after the worker's bounded shutdown: do not lose a copy merely
    /// because exit was the next input event, and never wait a second deadline.
    fn finish(&mut self, output: &mut impl TerminalSink) {
        if let Some(mut copy) = self.pending.take() {
            let delivered = matches!(copy.result.try_recv(), Ok(true));
            if copy.wanted(delivered) {
                copy_to_terminal(output, &copy.text);
            }
        }
    }

    /// The text of a waiting copy, once the terminal is to be asked for it.
    /// Cancellation safe: select can poll this alongside input, then replace the
    /// pending copy before polling it again. No detached task writes to stdout.
    async fn terminal_copy(&mut self) -> String {
        loop {
            let Some(copy) = &mut self.pending else {
                return pending().await;
            };
            let delivered = tokio::select! {
                biased;
                result = &mut copy.result => result.unwrap_or(false),
                () = tokio::time::sleep_until(copy.deadline) => {
                    tracing::debug!("native clipboard delivery exceeded its timeout");
                    false
                }
            };
            let copy = self.pending.take().unwrap();
            if copy.wanted(delivered) {
                // OSC 52 cannot acknowledge writes. Only a successful native
                // write can confirm delivery to the person copying the invite.
                self.delivered = delivered;
                return copy.text;
            }
        }
    }
}

fn copy_to_terminal(output: &mut impl TerminalSink, text: &str) {
    if let Err(error) = ignore_unsupported(output.apply(CopyToClipboard(text))) {
        tracing::warn!(%error, "could not write clipboard through OSC 52");
    }
}

#[cfg(test)]
fn copy_to_clipboard(
    output: &mut impl TerminalSink,
    native: &mut impl NativeClipboardSink,
    text: &str,
) {
    let mut delivery = ClipboardDelivery::default();
    delivery.copy(native, &text.into());
    delivery.finish(output);
}

struct TerminalOutput<W: std::io::Write>(W);

impl<W: std::io::Write> TerminalSink for TerminalOutput<W> {
    fn apply(&mut self, command: impl crossterm::Command) -> std::io::Result<()> {
        execute!(self.0, command)
    }
}

fn enable_terminal_features(output: &mut impl TerminalSink) -> std::io::Result<()> {
    ignore_unsupported(output.apply(EnableBracketedPaste))?;
    // Mouse reporting is the one feature with no graceful degradation: a TUI
    // that cannot read clicks or the wheel is worth refusing to start.
    output.apply(EnableMouseButtonReporting)?;
    ignore_unsupported(output.apply(PushModifiedKeyReporting))?;
    ignore_unsupported(output.apply(EnableTerminalThemeUpdates))?;
    // So the caret Shaman draws can stand steady and muted while the window is
    // without the keys, as a terminal's own cursor does (ADR 0075). A terminal
    // that reports nothing is taken to hold them always.
    ignore_unsupported(output.apply(EnableFocusChange))
}

/// Every restore is attempted even after one of them fails: leaving the terminal
/// in mouse capture is worse than a restore whose error nobody could act on. The
/// first failure is the one reported.
fn disable_terminal_features(output: &mut impl TerminalSink) -> std::io::Result<()> {
    let focus = ignore_unsupported(output.apply(DisableFocusChange));
    let theme_updates = ignore_unsupported(output.apply(DisableTerminalThemeUpdates));
    let modified_keys = ignore_unsupported(output.apply(PopModifiedKeyReporting));
    let mouse = output.apply(DisableMouseButtonReporting);
    let paste = ignore_unsupported(output.apply(DisableBracketedPaste));
    focus
        .and(theme_updates)
        .and(modified_keys)
        .and(mouse)
        .and(paste)
}

/// Gives the terminal back the screen it was showing and the cursor it was
/// showing it with. Both are attempted for the same reason the features above
/// are: a terminal left on the alternate screen is worse than a failed restore.
fn leave_terminal_screen(output: &mut impl TerminalSink) -> std::io::Result<()> {
    let screen = output.apply(LeaveAlternateScreen);
    let cursor = output.apply(Show);
    screen.and(cursor)
}

/// Takes the screen and then the input features, undoing whatever already
/// succeeded when a later step fails so a refusal to start never strands the
/// terminal half-configured.
fn enter_terminal_display(output: &mut impl TerminalSink) -> std::io::Result<()> {
    if let Err(error) = output
        .apply(EnterAlternateScreen)
        .and_then(|()| output.apply(Hide))
    {
        let _ = leave_terminal_screen(output);
        return Err(error);
    }
    if let Err(error) = enable_terminal_features(output) {
        let _ = disable_terminal_features(output);
        let _ = leave_terminal_screen(output);
        return Err(error);
    }
    Ok(())
}

/// Restores in the exact reverse of [`enter_terminal_display`], so a terminal
/// that ignored one of the features on the way in sees the matching restore.
fn leave_terminal_display(output: &mut impl TerminalSink) -> std::io::Result<()> {
    let features = disable_terminal_features(output);
    let screen = leave_terminal_screen(output);
    features.and(screen)
}

impl TerminalSession {
    fn enter() -> Result<Self> {
        let mut platform = termina::PlatformTerminal::new()?;
        platform.enter_raw_mode()?;
        let mut terminal = Terminal::new(frame_backend::FrameBackend::new(CrosstermBackend::new(
            std::io::BufWriter::with_capacity(FRAME_BUFFER_CAPACITY, platform),
        )))?;
        if let Err(error) = enter_terminal_display(&mut TerminalOutput(terminal.backend_mut())) {
            return Err(error.into());
        }
        // Entry always re-asserts the cursor: it wrote Hide past the memory, and
        // the terminal may have been handed back with any cursor at all.
        terminal.backend_mut().forget_cursor();
        Ok(Self { terminal })
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        if let Err(error) = leave_terminal_display(&mut TerminalOutput(self.terminal.backend_mut()))
        {
            tracing::warn!("could not restore the terminal: {error}");
        }
        // The Termina writer restores its captured platform mode on drop.
    }
}

#[cfg(test)]
mod tests {
    use crossterm::{
        Command,
        cursor::{Hide, MoveTo, Show},
        style::Print,
        terminal::{Clear, ClearType},
    };
    use ratatui::{
        Terminal,
        backend::{Backend, WindowSize},
        buffer::Cell,
        layout::{Position, Size},
    };

    use super::{
        Application, ApplicationEvent, ClipboardContent, DisableMouseButtonReporting,
        EnableMouseButtonReporting, FRAME_BUFFER_CAPACITY, NativeClipboard, NativeClipboardSink,
        PointerMotion, PopModifiedKeyReporting, PushModifiedKeyReporting, TerminalSink,
        copy_to_clipboard, draw_frame, enter_terminal_display,
        frame_backend::{FrameBackend, ansi, finish_frame, register_hyperlink},
        ignore_unsupported, leave_terminal_display,
    };
    use crate::{
        managed_client::ManagedEvent,
        protocol::{EffectiveSettings, Outlook, RemoteStatus, SettingsSnapshot},
    };

    #[test]
    fn the_first_frame_waits_until_the_initial_settings_snapshot_is_applied() {
        let mut application = Application::default();
        assert!(!application.first_frame_ready());

        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
                SettingsSnapshot {
                    settings: EffectiveSettings::default(),
                    pinned: Default::default(),
                    diagnostics: Vec::new(),
                },
            )))
            .expect("apply the initial settings snapshot");

        assert!(application.first_frame_ready());
    }

    /// A Session picker ranging Everywhere, though no Sidebar does, takes
    /// the reachability of each Remote it ranges over: a Remote stopping
    /// answering, and answering again, is what keeps its rows from being
    /// carried as current.
    #[test]
    fn a_picker_alone_everywhere_takes_a_remotes_reachability() {
        use crate::tui::{ApplicationTransition, CommandId, SemanticCommandId};
        let studio = Outlook::Remote("studio".to_owned());
        let mut application = Application::default();
        application
            .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                SemanticCommandId::SessionList,
            )))
            .expect("open the session picker");
        let mut discovery = None;
        for _ in 0..2 {
            if let ApplicationTransition::ListEverywhereRemotes(request) = application
                .handle_event(ApplicationEvent::Command(CommandId::ToggleSessionScope))
                .expect("widen the session picker")
            {
                discovery = Some(request);
            }
        }
        application
            .handle_event(ApplicationEvent::EverywhereRemotesListed {
                request: discovery.expect("Everywhere discovers its remotes"),
                remotes: vec![crate::protocol::Remote {
                    edit_revision: Default::default(),
                    name: "studio".to_owned(),
                    fingerprint: "studio-fingerprint".to_owned(),
                    ways: Vec::new(),
                    status: RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                }],
            })
            .expect("discover the remote");

        for event in [
            ManagedEvent::Recovering(crate::managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(5),
                unreachable: None,
            }),
            ManagedEvent::RemoteRecovered,
            ManagedEvent::RemoteRemoved,
        ] {
            assert!(
                application.accepts_catalog_event(&studio, &event),
                "{event:?} is taken"
            );
        }
    }

    /// Every followed Origin's Workspace listing is kept, so the Workspace
    /// Picker turned toward it opens on it at once, whether or not anything
    /// lists that Origin's Sessions.
    #[test]
    fn a_background_origins_workspace_listing_is_taken() {
        let application = Application::default();
        let event = ManagedEvent::WorkspaceListing(crate::protocol::WorkspaceListing {
            revision: crate::protocol::WorkspaceListingRevision {
                run: uuid::Uuid::nil(),
                changes: 0,
            },
            workspace_paths: crate::protocol::WorkspacePaths::default(),
            workspaces: Vec::new(),
        });

        assert!(application.accepts_catalog_event(&Outlook::Remote("studio".to_owned()), &event));
    }

    #[test]
    fn an_ignored_background_lifecycle_event_does_not_request_a_frame() {
        let application = Application::default();
        let event = ManagedEvent::RemoteRecovered;

        assert!(!application.accepts_catalog_event(&Outlook::Remote("studio".to_owned()), &event,));
        assert!(application.accepts_catalog_event(&Outlook::Local, &event));
    }

    /// Records what an ANSI terminal would receive. Going through `write_ansi`
    /// rather than `execute!` keeps the recording independent of the console the
    /// test process happens to be attached to, so the sequence is the same on
    /// Windows, macOS, and Linux.
    struct AnsiTranscript(String);

    impl TerminalSink for AnsiTranscript {
        fn apply(&mut self, command: impl Command) -> std::io::Result<()> {
            self.0.push_str(&ansi(&command)?);
            Ok(())
        }
    }

    impl AnsiTranscript {
        fn record(sequence: impl Fn(&mut Self) -> std::io::Result<()>) -> String {
            let mut transcript = Self(String::new());
            sequence(&mut transcript).expect("an ANSI transcript never fails to record");
            transcript.0
        }

        /// Positions the escape sequences within the transcript, in the order
        /// they were asked for, so a caller can assert that order is ascending.
        fn positions(transcript: &str, sequences: &[&str]) -> Vec<usize> {
            sequences
                .iter()
                .map(|sequence| {
                    transcript.find(sequence).unwrap_or_else(|| {
                        panic!("{sequence:?} is missing from the transcript {transcript:?}")
                    })
                })
                .collect()
        }
    }

    /// A ratatui backend that draws a frame as ANSI bytes through a sink, for
    /// the same cross-platform reason [`AnsiTranscript`] exists. The cursor
    /// methods flush the sink the way `CrosstermBackend` does (it writes them
    /// with `execute!`), so a write count taken through this backend is
    /// faithful to the production one.
    struct AnsiTranscriptBackend<W = Vec<u8>> {
        sink: W,
        refuses_to_draw: bool,
        size: Size,
    }

    impl AnsiTranscriptBackend {
        fn new() -> Self {
            Self::over(Vec::new())
        }

        /// A terminal `size` large, for a frame an Application draws whole.
        fn new_sized(size: Size) -> Self {
            Self {
                size,
                ..Self::new()
            }
        }

        /// Stands in for a terminal that goes away mid-frame.
        fn refusing_to_draw() -> Self {
            Self {
                refuses_to_draw: true,
                ..Self::new()
            }
        }

        fn transcript(&self) -> &str {
            std::str::from_utf8(&self.sink).expect("ANSI transcripts are UTF-8")
        }
    }

    impl<W: std::io::Write> AnsiTranscriptBackend<W> {
        const SIZE: Size = Size {
            width: 20,
            height: 5,
        };

        fn over(sink: W) -> Self {
            Self {
                sink,
                refuses_to_draw: false,
                size: Self::SIZE,
            }
        }

        fn queue(&mut self, command: impl Command) -> std::io::Result<()> {
            self.sink.write_all(ansi(&command)?.as_bytes())
        }

        fn execute(&mut self, command: impl Command) -> std::io::Result<()> {
            self.queue(command)?;
            self.sink.flush()
        }
    }

    impl<W: std::io::Write> Backend for AnsiTranscriptBackend<W> {
        fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            if self.refuses_to_draw {
                return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
            }
            for (column, row, cell) in content {
                self.queue(MoveTo(column, row))?;
                self.queue(Print(cell.symbol().to_owned()))?;
            }
            Ok(())
        }

        fn hide_cursor(&mut self) -> std::io::Result<()> {
            self.execute(Hide)
        }

        fn show_cursor(&mut self) -> std::io::Result<()> {
            self.execute(Show)
        }

        fn get_cursor_position(&mut self) -> std::io::Result<Position> {
            Ok(Position::new(0, 0))
        }

        fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> std::io::Result<()> {
            let position = position.into();
            self.execute(MoveTo(position.x, position.y))
        }

        fn clear(&mut self) -> std::io::Result<()> {
            self.execute(Clear(ClearType::All))
        }

        fn size(&self) -> std::io::Result<Size> {
            Ok(self.size)
        }

        fn window_size(&mut self) -> std::io::Result<WindowSize> {
            Ok(WindowSize {
                columns_rows: self.size,
                pixels: Size {
                    width: 0,
                    height: 0,
                },
            })
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.sink.flush()
        }
    }

    impl<W: std::io::Write> std::io::Write for AnsiTranscriptBackend<W> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.sink.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.sink.flush()
        }
    }

    /// Counts the writes a console would receive and keeps nothing else.
    #[derive(Default)]
    struct CountingWriter {
        writes: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl CountingWriter {
        fn counter(&self) -> std::rc::Rc<std::cell::Cell<usize>> {
            std::rc::Rc::clone(&self.writes)
        }
    }

    impl std::io::Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.writes.set(self.writes.get() + 1);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A frame with several changed runs and a caret, the shape a spinner
    /// frame has.
    fn a_busy_frame(frame: &mut ratatui::Frame, text: &'static str) {
        frame.render_widget(text, frame.area());
        frame.set_cursor_position(Position::new(3, 2));
    }

    /// termina's own writer is 128 bytes on Windows, so a several-KiB frame
    /// became dozens of WriteFile calls and the terminal could repaint between
    /// any two of them. With a frame-sized buffer and one flush per frame the
    /// whole frame -- bracket, diff, cursor -- is one write; without the
    /// buffer the same frame is several, so it is the buffering that
    /// collapses it.
    #[test]
    fn a_frame_reaches_the_terminal_as_one_write() {
        let console = CountingWriter::default();
        let writes = console.counter();
        let buffered = std::io::BufWriter::with_capacity(FRAME_BUFFER_CAPACITY, console);
        let mut terminal = Terminal::new(FrameBackend::new(AnsiTranscriptBackend::over(buffered)))
            .expect("a counting Terminal always starts");

        draw_frame(&mut terminal, false, |frame| {
            a_busy_frame(frame, "shaman\nis\nhere")
        })
        .expect("a counting console never fails");
        assert_eq!(writes.get(), 1, "a busy frame took more than one write");

        draw_frame(&mut terminal, false, |frame| {
            a_busy_frame(frame, "shaman\nis\nhere")
        })
        .expect("a counting console never fails");
        assert_eq!(writes.get(), 2, "an idle frame took more than one write");

        let console = CountingWriter::default();
        let writes = console.counter();
        let mut unbuffered = Terminal::new(FrameBackend::new(AnsiTranscriptBackend::over(console)))
            .expect("a counting Terminal always starts");
        draw_frame(&mut unbuffered, false, |frame| {
            a_busy_frame(frame, "shaman\nis\nhere")
        })
        .expect("a counting console never fails");
        assert!(
            writes.get() > 1,
            "an unbuffered frame collapsed to one write on its own, so the buffer proves nothing"
        );
    }

    /// The frame -- cell writes and the cursor trip they end with -- has to
    /// reach the terminal inside one synchronized update, or it is presented
    /// in pieces.
    #[test]
    fn a_frame_is_drawn_inside_one_synchronized_update() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());

        draw_frame(&mut terminal, false, |frame| {
            frame.render_widget("shaman", frame.area());
            frame.set_cursor_position(Position::new(3, 2));
        })
        .expect("an ANSI transcript never fails to record");

        let transcript = terminal.backend().inner().transcript();
        assert!(
            transcript.starts_with("\x1b[?2026h"),
            "the frame did not open a synchronized update: {transcript:?}"
        );
        assert!(
            transcript.ends_with("\x1b[?2026l"),
            "the frame did not close its synchronized update: {transcript:?}"
        );
        let positions = AnsiTranscript::positions(
            transcript,
            &[
                "\x1b[?2026h", // synchronized update opened
                "\x1b[?25l",   // cursor hidden
                "\x1b[1;1H",   // the frame's first painted cell
                "\x1b[3;4H",   // cursor parked at the composer caret
                "\x1b[?2026l", // synchronized update closed
            ],
        );
        assert!(
            positions.is_sorted(),
            "the frame was drawn out of order: {transcript:?}"
        );
    }

    /// A frame that fails part way through still has to close its synchronized
    /// update: a terminal left inside mode 2026 shows nothing further until its
    /// own timeout expires, including the sequences that restore the display.
    /// What reached the terminal before the failure -- the Hide ahead of the
    /// diff -- is exactly what the memory keeps, so the next frame recovers.
    #[test]
    fn a_frame_that_fails_to_draw_still_closes_its_synchronized_update() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::refusing_to_draw());

        let failure = draw_frame(&mut terminal, false, |frame| {
            frame.render_widget("shaman", frame.area());
            frame.set_cursor_position(Position::new(3, 2));
        })
        .expect_err("a terminal that refuses to draw fails the frame");

        assert_eq!(
            failure.kind(),
            std::io::ErrorKind::BrokenPipe,
            "the failure the draw reported is the one that survives: {failure}"
        );
        let transcript = terminal.backend().inner().transcript();
        assert!(
            transcript.starts_with("\x1b[?2026h"),
            "the frame did not open a synchronized update: {transcript:?}"
        );
        assert_eq!(
            transcript, "\x1b[?2026h\x1b[?25l\x1b[?2026l",
            "the failed frame left the terminal inside a synchronized update: {transcript:?}"
        );
    }

    type RecordingTerminal = Terminal<FrameBackend<AnsiTranscriptBackend>>;

    fn recording_terminal(backend: AnsiTranscriptBackend) -> RecordingTerminal {
        Terminal::new(FrameBackend::new(backend)).expect("a recording Terminal always starts")
    }

    /// Draws one frame and returns only what that frame wrote, so a test can
    /// look at a later frame without the first frame's full paint in the way.
    fn draw_recorded_frame(
        terminal: &mut RecordingTerminal,
        caret: Option<Position>,
        text: &'static str,
    ) -> String {
        let before = terminal.backend().inner().transcript().len();
        draw_frame(terminal, false, |frame| {
            frame.render_widget(text, frame.area());
            if let Some(caret) = caret {
                frame.set_cursor_position(caret);
            }
        })
        .expect("an ANSI transcript never fails to record");
        terminal.backend().inner().transcript()[before..].to_owned()
    }

    /// A frame that changes nothing says nothing: the hidden cursor is already
    /// parked at the caret.
    #[test]
    fn a_redraw_with_the_same_content_and_caret_writes_nothing_but_the_synchronized_update() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        let caret = Some(Position::new(3, 2));

        draw_recorded_frame(&mut terminal, caret, "shaman");
        let second = draw_recorded_frame(&mut terminal, caret, "shaman");

        assert_eq!(
            second, "\x1b[?2026h\x1b[?2026l",
            "an unchanged frame re-emitted cursor traffic"
        );
    }

    fn draw_hyperlink_frame(
        terminal: &mut RecordingTerminal,
        enabled: bool,
        text: &'static str,
        target: Option<&str>,
    ) -> String {
        let before = terminal.backend().inner().transcript().len();
        draw_frame(terminal, enabled, |frame| {
            frame.render_widget(text, frame.area());
            if let Some(target) = target {
                let width =
                    u16::try_from(unicode_width::UnicodeWidthStr::width(text)).unwrap_or(u16::MAX);
                register_hyperlink(frame.buffer_mut(), 0, 0, width, target);
            }
            finish_frame(frame.buffer_mut(), true);
        })
        .expect("an ANSI transcript never fails to record");
        terminal.backend().inner().transcript()[before..].to_owned()
    }

    #[test]
    fn hyperlink_cells_emit_osc8_and_idle_frames_reuse_the_terminal_state() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        let first = draw_hyperlink_frame(
            &mut terminal,
            true,
            "link",
            Some("https://example.test/one"),
        );
        assert!(first.contains("\x1b]8;;https://example.test/one\x1b\\"));
        assert!(first.contains("\x1b]8;;\x1b\\"));

        let idle = draw_hyperlink_frame(
            &mut terminal,
            true,
            "link",
            Some("https://example.test/one"),
        );
        assert_eq!(idle, "\x1b[?2026h\x1b[?2026l");
    }

    /// What an issue pictures reaches the terminal as a link to it, and an
    /// address no browser should open as none.
    #[test]
    fn an_issues_pictures_are_osc8_links_to_web_pages_alone() {
        use crate::tui::{Application, ApplicationEvent, IssuesAnswer, SemanticCommandId};
        use shaman_client_model::issues::{IssuesRequest, IssuesResponse};

        let mut application = Application::default();
        application
            .invoke_semantic(SemanticCommandId::IssuesToggle)
            .expect("open the browser");
        let summary = serde_json::json!({
            "issue": {
                "tracker": "github", "host": "github.com", "scope": "acme/widgets", "key": "7",
            },
            "display_key": "#7",
            "title": "Menu wobbles",
            "state": { "category": "open", "name": "Open" },
            "url": "https://github.com/acme/widgets/issues/7",
            "created_at": 1,
            "updated_at": 1,
            "writable": true,
        });
        let mut detail = summary.clone();
        detail["body"] = "![Shot](https://github.com/user-attachments/assets/shot.png) \
                          ![Trap](javascript:alert) [esc](https://a.test/\u{1b}]8;;x)"
            .into();
        detail["states"] = serde_json::json!([]);
        detail["capabilities"] = serde_json::json!({});
        detail["viewer_permissions"] = serde_json::json!({});
        while let Some((id, response)) =
            application
                .take_issues_asks()
                .into_iter()
                .find_map(|ask| match ask.request {
                    IssuesRequest::List(_) => Some((
                        ask.id,
                        IssuesResponse::List(
                            serde_json::from_value(serde_json::json!({ "entries": [summary] }))
                                .expect("a listing"),
                        ),
                    )),
                    IssuesRequest::Detail(_) => Some((
                        ask.id,
                        IssuesResponse::Detail(Box::new(
                            serde_json::from_value(detail.clone()).expect("an issue"),
                        )),
                    )),
                    _ => None,
                })
        {
            application
                .handle_event(ApplicationEvent::Issues(IssuesAnswer {
                    id,
                    result: Ok(response),
                }))
                .expect("the answer lands");
        }
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new_sized(Size::new(120, 24)));
        draw_frame(&mut terminal, true, |frame| application.render(frame))
            .expect("an ANSI transcript never fails to record");
        let drawn = terminal.backend().inner().transcript().to_owned();
        assert!(
            drawn.contains("\x1b]8;;https://github.com/user-attachments/assets/shot.png\x1b\\"),
            "{drawn:?}"
        );
        assert!(!drawn.contains("\x1b]8;;javascript"), "{drawn:?}");
        assert!(!drawn.contains("\x1b]8;;x"), "{drawn:?}");
    }

    #[test]
    fn changing_or_removing_only_a_target_repaints_its_visible_cell() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        draw_hyperlink_frame(&mut terminal, true, "界", Some("https://example.test/one"));

        let changed =
            draw_hyperlink_frame(&mut terminal, true, "界", Some("https://example.test/two"));
        assert!(changed.contains("\x1b]8;;https://example.test/two\x1b\\"));
        assert!(changed.contains('界'));
        assert!(
            !changed.contains("\x1b[1;2H"),
            "wide trailing cell was repainted"
        );

        let removed = draw_hyperlink_frame(&mut terminal, true, "界", None);
        assert!(removed.contains('界'));
        assert!(!removed.contains("\x1b]8;;https://"));
    }

    #[test]
    fn removing_a_link_cannot_repaint_over_a_new_wide_glyph() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        draw_hyperlink_frame(&mut terminal, true, "ab", Some("https://example.test/one"));

        let replaced = draw_hyperlink_frame(&mut terminal, true, "界", None);
        assert!(replaced.contains('界'));
        assert!(!replaced.contains("\x1b[1;2H"));
        assert!(!replaced.contains('b'));
    }

    #[test]
    fn an_occluding_wide_glyph_also_clears_the_link_without_overlap() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        draw_hyperlink_frame(&mut terminal, true, "ab", Some("https://example.test/one"));
        let before = terminal.backend().inner().transcript().len();
        draw_frame(&mut terminal, true, |frame| {
            frame.render_widget("界", frame.area());
            finish_frame(frame.buffer_mut(), false);
        })
        .unwrap();
        let replaced = &terminal.backend().inner().transcript()[before..];
        assert!(replaced.contains('界'));
        assert!(!replaced.contains("\x1b[1;2H"));
        assert!(!replaced.contains('b'));
    }

    #[test]
    fn ordinary_cells_keep_ratatuis_row_major_draw_order() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        let before = terminal.backend().inner().transcript().len();
        draw_frame(&mut terminal, false, |frame| {
            for (x, y, symbol) in [(0, 0, "a"), (1, 0, "b"), (0, 1, "c"), (1, 1, "d")] {
                frame.buffer_mut()[(x, y)].set_symbol(symbol);
            }
            finish_frame(frame.buffer_mut(), true);
        })
        .unwrap();
        let frame = &terminal.backend().inner().transcript()[before..];
        let positions =
            AnsiTranscript::positions(frame, &["\x1b[1;1H", "\x1b[1;2H", "\x1b[2;1H", "\x1b[2;2H"]);
        assert!(
            positions.is_sorted(),
            "cell diff became column-major: {frame:?}"
        );
    }

    #[test]
    fn unsupported_terminals_emit_no_hyperlink_sequences() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        let frame = draw_hyperlink_frame(
            &mut terminal,
            false,
            "link",
            Some("https://example.test/one"),
        );
        assert!(!frame.contains("\x1b]8;;"));
    }

    /// The terminal's cursor is hidden once and stays hidden: Shaman draws the
    /// caret itself (ADR 0075), so no frame -- with a caret or without, changed
    /// or not -- ever shows it, and none hides it a second time.
    #[test]
    fn the_terminal_cursor_is_hidden_once_and_never_shown() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        let caret = Some(Position::new(3, 2));

        let mut frames = draw_recorded_frame(&mut terminal, caret, "shaman");
        frames += &draw_recorded_frame(&mut terminal, caret, "sura");
        frames += &draw_recorded_frame(&mut terminal, None, "sura");
        frames += &draw_recorded_frame(&mut terminal, None, "shaman");
        frames += &draw_recorded_frame(&mut terminal, caret, "shaman");

        assert_eq!(
            frames.matches("\x1b[?25l").count(),
            1,
            "a hidden cursor was hidden again: {frames:?}"
        );
        assert!(
            !frames.contains("\x1b[?25h"),
            "the terminal's cursor was shown: {frames:?}"
        );
    }

    /// A resumed terminal may have been handed back with any cursor, so the
    /// first frame after forgetting hides it and parks it afresh.
    #[test]
    fn forgetting_the_cursor_makes_the_next_frame_hide_and_park_it_again() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        let caret = Some(Position::new(3, 2));

        draw_recorded_frame(&mut terminal, caret, "shaman");
        terminal.backend_mut().forget_cursor();
        let resumed = draw_recorded_frame(&mut terminal, caret, "shaman");

        assert_eq!(
            resumed, "\x1b[?2026h\x1b[?25l\x1b[3;4H\x1b[?2026l",
            "the first frame after forgetting did not hide and park the cursor"
        );
    }

    /// The hidden cursor follows the caret, since an input method composes
    /// where it is parked: a caret that moves over unchanged cells costs the
    /// one move.
    #[test]
    fn a_moved_caret_over_unchanged_content_writes_only_the_move() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());

        draw_recorded_frame(&mut terminal, Some(Position::new(3, 2)), "shaman");
        let moved = draw_recorded_frame(&mut terminal, Some(Position::new(4, 2)), "shaman");

        assert_eq!(
            moved, "\x1b[?2026h\x1b[3;5H\x1b[?2026l",
            "a moved caret wrote more than its move"
        );
    }

    /// A repaint leaves the terminal's cursor on the last cell it wrote, so
    /// the frame parks it at the caret again -- hidden throughout, with
    /// nothing said about its visibility.
    #[test]
    fn a_changed_diff_parks_the_hidden_cursor_at_the_caret_again() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());
        let caret = Some(Position::new(3, 2));

        draw_recorded_frame(&mut terminal, caret, "shaman");
        let repainted = draw_recorded_frame(&mut terminal, caret, "sura");

        let positions = AnsiTranscript::positions(
            &repainted,
            &[
                "\x1b[?2026h", // synchronized update opened
                "\x1b[1;4H",   // the changed cell repainted
                "\x1b[3;4H",   // cursor parked at the composer caret
                "\x1b[?2026l", // synchronized update closed
            ],
        );
        assert!(
            positions.is_sorted(),
            "the cursor was not parked after the repaint: {repainted:?}"
        );
        assert!(
            !repainted.contains("\x1b[?25"),
            "a repaint spoke of the cursor's visibility: {repainted:?}"
        );
    }

    /// Before the first frame nothing is known about the cursor, so it is
    /// hidden ahead of the first repaint: a terminal that ignores mode 2026
    /// presents the diff as it is written, with a shown cursor riding along.
    #[test]
    fn the_first_frame_hides_the_cursor_ahead_of_its_repaint() {
        let mut terminal = recording_terminal(AnsiTranscriptBackend::new());

        let first = draw_recorded_frame(&mut terminal, Some(Position::new(3, 2)), "shaman");

        let positions = AnsiTranscript::positions(
            &first,
            &[
                "\x1b[?25l", // cursor hidden ahead of the diff
                "\x1b[1;1H", // the frame's first painted cell
                "\x1b[3;4H", // cursor parked at the composer caret
            ],
        );
        assert!(
            positions.is_sorted(),
            "the first repaint was not hidden: {first:?}"
        );
    }

    /// Synchronized output is per frame. Entering or leaving the display with
    /// mode 2026 still on would hold every later repaint hostage.
    #[test]
    fn synchronized_output_is_never_part_of_entering_or_leaving_the_display() {
        for transcript in [
            AnsiTranscript::record(enter_terminal_display),
            AnsiTranscript::record(leave_terminal_display),
        ] {
            assert!(
                !transcript.contains("?2026"),
                "synchronized output leaked into the display lifecycle: {transcript:?}"
            );
        }
    }

    #[test]
    fn a_stalled_native_write_leaves_copy_responsive_and_only_keeps_the_latest_waiting_text() {
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;

        let (started, writing) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let resume = Arc::new(Mutex::new(resume));
        let (written, copies) = mpsc::channel();
        let mut native = super::clipboard_thread::ClipboardThread::new(move || {
            let started = started.clone();
            let resume = resume.clone();
            let written = written.clone();
            NativeClipboard::new(move |target, content: &ClipboardContent| {
                let text = content.text.as_str();
                if target == super::NativeClipboardTarget::Clipboard {
                    if text == "first" {
                        started.send(()).unwrap();
                        let _ = resume.lock().unwrap().recv();
                    }
                    written.send(text.to_owned()).unwrap();
                }
                Ok(())
            })
        })
        .with_exit_timeout(Duration::from_millis(100));
        let mut terminal = AnsiTranscript(String::new());
        let mut delivery = super::ClipboardDelivery::default();
        delivery.copy(&mut native, &"first".into());
        writing.recv_timeout(Duration::from_secs(1)).unwrap();
        delivery.copy(&mut native, &"second".into());
        delivery.copy(&mut native, &"latest".into());
        assert!(terminal.0.is_empty());
        assert!(copies.try_recv().is_err());

        release.send(()).unwrap();
        assert!(native.shutdown());
        assert_eq!(copies.try_iter().collect::<Vec<_>>(), ["first", "latest"]);
        // The terminal is asked for the latest alone, as the native Clipboard was.
        delivery.finish(&mut terminal);
        assert_eq!(terminal.0, "\x1b]52;c;bGF0ZXN0\x07");
    }

    #[tokio::test]
    async fn rich_native_success_keeps_html_and_does_not_write_terminal_text() {
        let content = crate::tui::ClipboardContent {
            text: "**chosen**".into(),
            html: Some("<p><strong>chosen</strong></p>\n".into()),
        };
        let mut offered = Vec::new();
        let terminal = AnsiTranscript(String::new());
        let mut delivery = super::ClipboardDelivery::default();
        let mut native = NativeClipboard::new(|target, content: &crate::tui::ClipboardContent| {
            offered.push((target, content.clone()));
            Ok(())
        });
        delivery.copy(&mut native, &content);
        assert!(futures_util::FutureExt::now_or_never(delivery.terminal_copy()).is_none());
        assert!(terminal.0.is_empty());
        assert_eq!(
            offered[0],
            (super::NativeClipboardTarget::Clipboard, content)
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            offered[1],
            (super::NativeClipboardTarget::Primary, "**chosen**".into())
        );
    }

    #[tokio::test]
    async fn rich_failure_falls_back_to_markdown_and_terminal_failure_is_log_only() {
        let content = ClipboardContent {
            text: "**chosen**".into(),
            html: Some("<strong>chosen</strong>".into()),
        };
        for kind in [
            std::io::ErrorKind::BrokenPipe,
            std::io::ErrorKind::Unsupported,
        ] {
            let mut native = NativeClipboard::new(|_, _: &ClipboardContent| {
                Err(arboard::Error::ClipboardNotSupported)
            });
            let mut delivery = super::ClipboardDelivery::default()
                .with_timeout(std::time::Duration::from_millis(5));
            let mut terminal = AnsiTranscript(String::new());
            delivery.copy(&mut native, &content);
            assert!(terminal.0.is_empty());
            let text = delivery.terminal_copy().await;
            super::copy_to_terminal(&mut terminal, &text);
            assert_eq!(terminal.0, "\x1b]52;c;KipjaG9zZW4qKg==\x07");
            let log = record_log(|| super::copy_to_terminal(&mut FailedTerminal(kind), &text));
            assert_eq!(
                log.contains("WARN"),
                kind != std::io::ErrorKind::Unsupported
            );
            assert!(!log.contains("chosen"));
        }
    }

    #[tokio::test]
    async fn superseded_rich_completions_cannot_fall_back_and_pending_formats_stay_paired() {
        use std::sync::{Arc, Mutex, mpsc};
        for latest_is_rich in [true, false] {
            let (entered, writing) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let resume = Arc::new(Mutex::new(resume));
            let (offered, copies) = mpsc::channel();
            let mut native = super::clipboard_thread::ClipboardThread::new(move || {
                let entered = entered.clone();
                let resume = resume.clone();
                let offered = offered.clone();
                NativeClipboard::new(move |target, content: &ClipboardContent| {
                    if target != super::NativeClipboardTarget::Clipboard {
                        return Ok(());
                    }
                    offered.send(content.clone()).unwrap();
                    if content.text == "first" {
                        entered.send(()).unwrap();
                        let _ = resume.lock().unwrap().recv();
                        Err(arboard::Error::ClipboardNotSupported)
                    } else {
                        Ok(())
                    }
                })
            })
            .with_exit_timeout(std::time::Duration::from_millis(100));
            let first = ClipboardContent {
                text: "first".into(),
                html: Some("<p>first</p>".into()),
            };
            let replaced = ClipboardContent {
                text: "replaced".into(),
                html: Some("<h1>replaced</h1>".into()),
            };
            let latest = ClipboardContent {
                text: "latest".into(),
                html: latest_is_rich.then(|| "<em>latest</em>".into()),
            };
            let mut delivery = super::ClipboardDelivery::default()
                .with_timeout(std::time::Duration::from_millis(5));
            let terminal = AnsiTranscript(String::new());
            delivery.copy(&mut native, &first);
            writing
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            delivery.copy(&mut native, &replaced);
            delivery.copy(&mut native, &latest);
            release.send(()).unwrap();
            assert!(native.shutdown());
            assert_eq!(copies.try_iter().collect::<Vec<_>>(), [first, latest]);
            // Neither copy the latest replaced reaches the terminal, and a
            // plain-text latest does only now that its native write settled.
            assert_eq!(
                futures_util::FutureExt::now_or_never(delivery.terminal_copy()).as_deref(),
                (!latest_is_rich).then_some("latest")
            );
            assert!(terminal.0.is_empty());
        }
    }

    #[tokio::test]
    async fn plain_copy_reaches_the_terminal_only_once_the_native_write_has_settled() {
        use std::sync::{Arc, Mutex, mpsc};
        // The terminal's Clipboard can be the machine's own. Asked while the
        // native write is under way, it takes the Clipboard from under it.
        for delivered in [true, false] {
            let (entered, writing) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let resume = Arc::new(Mutex::new(resume));
            let mut native = super::clipboard_thread::ClipboardThread::new(move || {
                let entered = entered.clone();
                let resume = resume.clone();
                NativeClipboard::new(move |target, _: &ClipboardContent| {
                    if target != super::NativeClipboardTarget::Clipboard {
                        return Ok(());
                    }
                    entered.send(()).unwrap();
                    let _ = resume.lock().unwrap().recv();
                    if delivered {
                        Ok(())
                    } else {
                        Err(arboard::Error::ClipboardNotSupported)
                    }
                })
            })
            .with_exit_timeout(std::time::Duration::from_millis(100));
            let mut delivery =
                super::ClipboardDelivery::default().with_timeout(std::time::Duration::from_secs(5));
            let terminal = AnsiTranscript(String::new());
            delivery.copy(&mut native, &"chosen".into());
            writing
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            assert!(futures_util::FutureExt::now_or_never(delivery.terminal_copy()).is_none());
            assert!(terminal.0.is_empty());
            release.send(()).unwrap();
            let text =
                tokio::time::timeout(std::time::Duration::from_secs(1), delivery.terminal_copy())
                    .await
                    .unwrap();
            assert_eq!(text, "chosen");
            assert_eq!(delivery.delivered, delivered);
            assert!(futures_util::FutureExt::now_or_never(delivery.terminal_copy()).is_none());
            assert!(native.shutdown());
        }
    }

    #[tokio::test]
    async fn plain_copy_reaches_the_terminal_despite_a_stalled_native_write_or_an_exit() {
        use std::sync::{Arc, Mutex, mpsc};
        for exiting in [true, false] {
            let (entered, writing) = mpsc::channel();
            let (release, resume) = mpsc::channel::<()>();
            let resume = Arc::new(Mutex::new(resume));
            let mut native = super::clipboard_thread::ClipboardThread::new(move || {
                let entered = entered.clone();
                let resume = resume.clone();
                NativeClipboard::new(move |target, _: &ClipboardContent| {
                    if target == super::NativeClipboardTarget::Clipboard {
                        entered.send(()).unwrap();
                        let _ = resume.lock().unwrap().recv();
                    }
                    Ok(())
                })
            })
            .with_exit_timeout(std::time::Duration::from_millis(5));
            let mut delivery = super::ClipboardDelivery::default()
                .with_timeout(std::time::Duration::from_millis(5));
            let mut terminal = AnsiTranscript(String::new());
            delivery.copy(&mut native, &"chosen".into());
            writing
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            assert!(terminal.0.is_empty());
            if exiting {
                assert!(!native.shutdown());
                delivery.finish(&mut terminal);
            } else {
                let text = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    delivery.terminal_copy(),
                )
                .await
                .unwrap();
                super::copy_to_terminal(&mut terminal, &text);
            }
            assert_eq!(terminal.0, "\x1b]52;c;Y2hvc2Vu\x07");
            drop(release);
        }
    }

    #[tokio::test]
    async fn stalled_rich_native_access_has_bounded_fallback_and_shutdown() {
        use std::sync::{Arc, Mutex, mpsc};
        for stall_creation in [true, false] {
            let (entered, stalled) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let resume = Arc::new(Mutex::new(resume));
            let (done, finished) = mpsc::channel();
            let mut native = super::clipboard_thread::ClipboardThread::new(move || {
                if stall_creation {
                    entered.send(()).unwrap();
                    let _ = resume.lock().unwrap().recv();
                }
                let entered = entered.clone();
                let resume = resume.clone();
                let done = done.clone();
                NativeClipboard::new(move |target, _: &ClipboardContent| {
                    if target == super::NativeClipboardTarget::Clipboard {
                        if !stall_creation {
                            entered.send(()).unwrap();
                            let _ = resume.lock().unwrap().recv();
                        }
                        done.send(()).unwrap();
                        return Err(arboard::Error::ClipboardNotSupported);
                    }
                    Ok(())
                })
            })
            .with_exit_timeout(std::time::Duration::from_millis(5));
            let mut delivery = super::ClipboardDelivery::default()
                .with_timeout(std::time::Duration::from_millis(5));
            let mut terminal = AnsiTranscript(String::new());
            let content = ClipboardContent {
                text: "**chosen**".into(),
                html: Some("<strong>chosen</strong>".into()),
            };
            delivery.copy(&mut native, &content);
            stalled
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            let text =
                tokio::time::timeout(std::time::Duration::from_secs(1), delivery.terminal_copy())
                    .await
                    .unwrap();
            super::copy_to_terminal(&mut terminal, &text);
            assert_eq!(terminal.0, "\x1b]52;c;KipjaG9zZW4qKg==\x07");
            let began = std::time::Instant::now();
            assert!(!native.shutdown());
            assert!(began.elapsed() < std::time::Duration::from_millis(120));
            release.send(()).unwrap();
            finished
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            assert!(futures_util::FutureExt::now_or_never(delivery.terminal_copy()).is_none());
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rich_success_is_reported_before_a_stalled_or_unsupported_primary_selection() {
        use std::sync::{Arc, Mutex, mpsc};
        let (entered, stalled) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let resume = Arc::new(Mutex::new(resume));
        let mut native = super::clipboard_thread::ClipboardThread::new(move || {
            let entered = entered.clone();
            let resume = resume.clone();
            NativeClipboard::new(move |target, content: &ClipboardContent| {
                if target == super::NativeClipboardTarget::Primary {
                    assert_eq!(content, &ClipboardContent::from("chosen"));
                    entered.send(()).unwrap();
                    let _ = resume.lock().unwrap().recv();
                    return Err(arboard::Error::ClipboardNotSupported);
                }
                Ok(())
            })
        })
        .with_exit_timeout(std::time::Duration::from_millis(100));
        let mut delivery =
            super::ClipboardDelivery::default().with_timeout(std::time::Duration::ZERO);
        let terminal = AnsiTranscript(String::new());
        delivery.copy(
            &mut native,
            &ClipboardContent {
                text: "chosen".into(),
                html: Some("<p>chosen</p>".into()),
            },
        );
        stalled
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert!(futures_util::FutureExt::now_or_never(delivery.terminal_copy()).is_none());
        release.send(()).unwrap();
        assert!(native.shutdown());
        assert!(futures_util::FutureExt::now_or_never(delivery.terminal_copy()).is_none());
        assert!(terminal.0.is_empty());
    }

    #[tokio::test]
    async fn exiting_after_rich_copy_preserves_success_or_flushes_the_latest_fallback() {
        for delivered in [true, false] {
            let mut native = super::clipboard_thread::ClipboardThread::new(move || {
                NativeClipboard::new(move |_, _: &ClipboardContent| {
                    if delivered {
                        Ok(())
                    } else {
                        Err(arboard::Error::ClipboardNotSupported)
                    }
                })
            })
            .with_exit_timeout(std::time::Duration::from_millis(100));
            let mut delivery = super::ClipboardDelivery::default();
            let mut terminal = AnsiTranscript(String::new());
            delivery.copy(
                &mut native,
                &ClipboardContent {
                    text: "chosen".into(),
                    html: Some("<p>chosen</p>".into()),
                },
            );
            assert!(native.shutdown());
            delivery.finish(&mut terminal);
            assert_eq!(
                terminal.0,
                if delivered {
                    ""
                } else {
                    "\x1b]52;c;Y2hvc2Vu\x07"
                }
            );
        }
    }

    #[test]
    fn copying_an_invite_writes_the_same_text_to_both_clipboards() {
        let mut native = RecordingClipboard::default();
        let mut terminal = AnsiTranscript(String::new());
        copy_to_clipboard(&mut terminal, &mut native, "shaman-v1-example");

        assert_eq!(terminal.0, "\x1b]52;c;c2hhbWFuLXYxLWV4YW1wbGU=\x07");
        assert_eq!(native.0, ["shaman-v1-example"]);
    }

    #[test]
    fn copying_a_text_selection_preserves_unicode_and_newlines_in_both_clipboards() {
        let mut native = RecordingClipboard::default();
        let mut terminal = AnsiTranscript(String::new());
        copy_to_clipboard(&mut terminal, &mut native, "Hello\n界🙂");

        assert_eq!(native.0, ["Hello\n界🙂"]);
        assert_eq!(terminal.0, "\x1b]52;c;SGVsbG8K55WM8J+Zgg==\x07");
    }

    #[tokio::test]
    async fn rendered_markdown_selection_reaches_clipboard_destinations_in_both_copy_modes() {
        use crate::protocol::{
            Message, MessageId, MessageRole, MessageStatus, ModelAvailability, Session, SessionId,
            SessionRevision, SessionSnapshot, SessionStatus, SidebarVisibility, TextSelectionCopy,
            TranscriptItem, Turn, TurnId, TurnStatus, Workspace,
        };
        use crate::tui::{ApplicationTransition, CommandId, SemanticCommandId};
        use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let directory = tempfile::tempdir().unwrap();
        let workspace = dunce::canonicalize(directory.path()).unwrap();
        for mode in [TextSelectionCopy::Manual, TextSelectionCopy::Release] {
            let mut application = Application::new(&workspace, Default::default());
            let mut settings = EffectiveSettings::default();
            settings.text_selection.copy = mode;
            settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
            application
                .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
                    SettingsSnapshot {
                        settings,
                        pinned: Default::default(),
                        diagnostics: vec![],
                    },
                )))
                .unwrap();
            let message_id = MessageId::new();
            let turn_id = TurnId::new();
            application
                .handle_event(ApplicationEvent::SessionAttached(SessionSnapshot {
                    linked_issues: Vec::new(),
                    linked_pull_requests: Vec::new(),
                    title: String::new(),
                    title_pending: false,
                    icon: None,
                    session: Session {
                        pending_move: None,
                        checkout: None,
                        context_fill: None,
                        prompt_cache: None,
                        id: SessionId::new(),
                        execution_directory: crate::protocol::ExecutionDirectory {
                            path: workspace.clone(),
                        },
                        workspace: Workspace::directory(workspace.clone()),
                        agent_selection: None,
                        agent_selection_availability: ModelAvailability::Available,
                        approval_posture: None,
                        status: SessionStatus::Idle,
                        working_since: None,
                        monitoring_since: None,
                        parent: None,
                        remote_parent: None,
                    },
                    revision: SessionRevision::INITIAL,
                    prompts: vec![],
                    turns: vec![Turn {
                        id: turn_id,
                        prompt_id: None,
                        compaction_requested: None,
                        agent: None,
                        status: TurnStatus::Completed,
                        started_at: None,
                        settled_at: None,
                        last_output_at: None,
                        usage: None,
                        cost: None,
                        cost_basis: None,
                        cost_details: None,
                        model_shares: Vec::new(),
                    }],
                    messages: vec![Message {
                        id: message_id,
                        turn_id,
                        role: MessageRole::Agent,
                        status: MessageStatus::Completed,
                        content: "Some **chosen** words".into(),
                        model: None,
                        references: Vec::new(),
                        skill_invocations: vec![],
                        attachments: Vec::new(),
                        pictures: Vec::new(),
                        truncated: false,
                        author: None,
                    }],
                    activities: vec![],
                    transcript: vec![TranscriptItem::Message { message_id }],
                    subagent_interventions: vec![],
                    pending_approvals: Vec::new(),
                    submitting_approvals: Vec::new(),
                    pending_approvals_revision: crate::protocol::SessionRevision(0),
                    watches: Vec::new(),
                    waiting_on_subagents: None,
                    current_model: None,
                    subagent_usage: None,
                    total_cost: None,
                    own_cost: None,
                    attachments: Vec::new(),
                    queued_delegations: 0,
                }))
                .unwrap();
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| application.render(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            let start = (0..24)
                .find_map(|y| {
                    let row = (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>();
                    row.find("Some chosen").map(|x| (x as u16, y))
                })
                .expect("the agent message is painted");
            let mut released = ApplicationTransition::Continue;
            for (kind, column) in [
                (MouseEventKind::Down(MouseButton::Left), start.0),
                (MouseEventKind::Drag(MouseButton::Left), start.0 + 16),
                (MouseEventKind::Up(MouseButton::Left), start.0 + 16),
            ] {
                released = application
                    .handle_terminal_event(Event::Mouse(MouseEvent {
                        kind,
                        column,
                        row: start.1,
                        modifiers: KeyModifiers::NONE,
                    }))
                    .unwrap();
            }
            let transition = if mode == TextSelectionCopy::Manual {
                assert_eq!(released, ApplicationTransition::Continue);
                application
                    .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
                        SemanticCommandId::TextSelectionCopy,
                    )))
                    .unwrap()
            } else {
                released
            };
            let ApplicationTransition::CopyToClipboard(text) = transition else {
                panic!("expected a copy")
            };
            let mut offered = Vec::new();
            let ansi = AnsiTranscript(String::new());
            {
                let mut native = NativeClipboard::new(|target, content: &ClipboardContent| {
                    offered.push((target, content.clone()));
                    Ok(())
                });
                let mut delivery = super::ClipboardDelivery::default();
                delivery.copy(&mut native, &text);
                assert!(futures_util::FutureExt::now_or_never(delivery.terminal_copy()).is_none());
            }
            assert_eq!(
                offered[0],
                (
                    super::NativeClipboardTarget::Clipboard,
                    ClipboardContent {
                        text: "Some chosen words".into(),
                        html: Some("<p>Some <strong>chosen</strong> words</p>\n".into())
                    }
                )
            );
            #[cfg(target_os = "linux")]
            assert_eq!(
                offered[1],
                (
                    super::NativeClipboardTarget::Primary,
                    "Some chosen words".into()
                )
            );
            assert!(ansi.0.is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn text_selection_and_invite_copies_also_fill_the_native_primary_selection() {
        use super::NativeClipboardTarget::{Clipboard, Primary};

        let mut offered = Vec::new();
        let mut terminal = AnsiTranscript(String::new());
        {
            let mut native = NativeClipboard::new(|target, content: &ClipboardContent| {
                let text = content.text.as_str();
                offered.push((target, text.to_owned()));
                Ok(())
            });
            copy_to_clipboard(&mut terminal, &mut native, "Hello\n界🙂");
            copy_to_clipboard(&mut terminal, &mut native, "shaman-v1-example");
        }

        assert_eq!(
            offered,
            [
                (Clipboard, "Hello\n界🙂".to_owned()),
                (Primary, "Hello\n界🙂".to_owned()),
                (Clipboard, "shaman-v1-example".to_owned()),
                (Primary, "shaman-v1-example".to_owned()),
            ]
        );
        assert_eq!(
            terminal.0,
            "\x1b]52;c;SGVsbG8K55WM8J+Zgg==\x07\x1b]52;c;c2hhbWFuLXYxLWV4YW1wbGU=\x07"
        );
    }

    #[derive(Default)]
    struct RecordingClipboard(Vec<String>);

    impl NativeClipboardSink for RecordingClipboard {
        fn copy(
            &mut self,
            content: &ClipboardContent,
            completed: impl FnOnce(bool) + Send + 'static,
        ) {
            self.0.push(content.text.clone());
            completed(true);
        }
    }

    struct FailedTerminal(std::io::ErrorKind);

    impl TerminalSink for FailedTerminal {
        fn apply(&mut self, _: impl Command) -> std::io::Result<()> {
            Err(self.0.into())
        }
    }

    fn record_log(action: impl FnOnce()) -> String {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clipboard.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(std::sync::Arc::new(std::fs::File::create(&path).unwrap()))
            .finish();
        tracing::subscriber::with_default(subscriber, action);
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn an_osc_52_io_failure_is_logged_without_failing_the_copy() {
        let log = record_log(|| {
            let mut terminal = FailedTerminal(std::io::ErrorKind::BrokenPipe);
            let mut native = RecordingClipboard::default();
            copy_to_clipboard(&mut terminal, &mut native, "private copied text");
            assert_eq!(native.0, ["private copied text"]);
        });
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("OSC 52"), "{log}");
        assert!(!log.contains("private copied text"), "{log}");
    }

    #[test]
    fn unsupported_osc_52_still_copies_natively_without_a_warning() {
        let log = record_log(|| {
            let mut terminal = FailedTerminal(std::io::ErrorKind::Unsupported);
            let mut native = RecordingClipboard::default();
            copy_to_clipboard(&mut terminal, &mut native, "shaman-v1-example");
            assert_eq!(native.0, ["shaman-v1-example"]);
        });
        assert!(log.is_empty(), "{log}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unsupported_primary_selection_logs_at_debug_without_counting_as_a_clipboard_failure() {
        use super::NativeClipboardTarget::{Clipboard, Primary};

        let mut terminal = AnsiTranscript(String::new());
        let mut copied = Vec::new();
        let log = record_log(|| {
            let mut native = NativeClipboard::new(|target, content: &ClipboardContent| {
                match (target, content.text.as_str()) {
                    (Clipboard, "failed") => Err(arboard::Error::ClipboardNotSupported),
                    (Clipboard, _) => {
                        copied.push(content.text.clone());
                        Ok(())
                    }
                    (Primary, "failed") => Ok(()),
                    (Primary, _) => Err(arboard::Error::ClipboardNotSupported),
                }
            });
            for text in ["one", "two", "failed"] {
                copy_to_clipboard(&mut terminal, &mut native, text);
            }
        });

        assert_eq!(copied, ["one", "two"]);
        assert_eq!(
            terminal.0,
            "\x1b]52;c;b25l\x07\x1b]52;c;dHdv\x07\x1b]52;c;ZmFpbGVk\x07"
        );
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 3, "{log}");
        for line in &lines[..2] {
            assert!(line.contains("DEBUG"), "{log}");
            assert!(line.contains("primary selection"), "{log}");
        }
        assert!(lines[2].contains("WARN"), "{log}");
        assert!(lines[2].contains("native clipboard"), "{log}");
    }

    #[test]
    fn native_failures_warn_once_per_run_and_never_suppress_osc_52() {
        let mut terminal = AnsiTranscript(String::new());
        let mut offered = Vec::new();
        let log = record_log(|| {
            let mut native = NativeClipboard::new(|target, content: &ClipboardContent| {
                let text = content.text.as_str();
                if target != super::NativeClipboardTarget::Clipboard {
                    return Ok(());
                }
                offered.push(text.to_owned());
                if text == "ok" {
                    Ok(())
                } else {
                    Err(arboard::Error::ClipboardNotSupported)
                }
            });
            for text in ["one", "two", "ok", "three"] {
                copy_to_clipboard(&mut terminal, &mut native, text);
            }
        });

        assert_eq!(offered, ["one", "two", "ok", "three"]);
        assert_eq!(
            terminal.0,
            "\x1b]52;c;b25l\x07\x1b]52;c;dHdv\x07\x1b]52;c;b2s=\x07\x1b]52;c;dGhyZWU=\x07"
        );
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 3, "{log}");
        assert!(lines[0].contains("WARN"), "{log}");
        assert!(lines[1].contains("DEBUG"), "{log}");
        assert!(lines[2].contains("DEBUG"), "{log}");
        assert!(
            lines.iter().all(|line| line.contains("native clipboard")),
            "{log}"
        );
    }

    /// The screen has to be taken before the input features are turned on: a
    /// terminal that starts reporting mouse and paste input while the shell is
    /// still on screen delivers that input to whatever is running there.
    #[test]
    fn entering_the_display_takes_the_screen_before_arming_the_input_features() {
        let transcript = AnsiTranscript::record(enter_terminal_display);
        let positions = AnsiTranscript::positions(
            &transcript,
            &[
                "\x1b[?1049h", // alternate screen
                "\x1b[?25l",   // cursor hidden
                "\x1b[?2004h", // bracketed paste
                "\x1b[?1000h", // mouse button reporting
                "\x1b[?1006h", // SGR mouse encoding
                "\x1b[?1002h", // button-motion reporting
                "\x1b[>1u",    // modified key reporting
                "\x1b[?2031h", // terminal Theme updates
                "\x1b[?1004h", // focus reporting
            ],
        );
        assert!(
            positions.is_sorted(),
            "the display was entered out of order: {transcript:?}"
        );
    }

    /// The exact reverse of entering. Restoring the features only after the
    /// screen is given back would leave them armed over the shell for as long as
    /// the restore takes, which is the same window entering avoids.
    #[test]
    fn leaving_the_display_restores_in_the_reverse_of_the_order_it_took() {
        let transcript = AnsiTranscript::record(leave_terminal_display);
        let positions = AnsiTranscript::positions(
            &transcript,
            &[
                "\x1b[?1004l", // focus reporting
                "\x1b[?2031l", // terminal Theme updates
                "\x1b[<1u",    // modified key reporting
                "\x1b[?1002l", // button-motion reporting
                "\x1b[?1006l", // SGR mouse encoding
                "\x1b[?1000l", // mouse button reporting
                "\x1b[?2004l", // bracketed paste
                "\x1b[?1049l", // alternate screen
                "\x1b[?25h",   // cursor shown
            ],
        );
        assert!(
            positions.is_sorted(),
            "the display was restored out of order: {transcript:?}"
        );
    }

    /// Anything the TUI turns on has to be turned off again, or it outlives the
    /// process in the terminal that hosted it.
    #[test]
    fn every_feature_entering_the_display_turns_on_is_turned_off_again() {
        let entered = AnsiTranscript::record(enter_terminal_display);
        let left = AnsiTranscript::record(leave_terminal_display);
        assert!(
            !entered.contains("\x1b[?1003h"),
            "any-motion tracking stays off"
        );
        for (enabled, disabled) in [
            ("\x1b[?1049h", "\x1b[?1049l"),
            ("\x1b[?25l", "\x1b[?25h"),
            ("\x1b[?2004h", "\x1b[?2004l"),
            ("\x1b[?1000h", "\x1b[?1000l"),
            ("\x1b[?1006h", "\x1b[?1006l"),
            ("\x1b[?1002h", "\x1b[?1002l"),
            ("\x1b[>1u", "\x1b[<1u"),
            ("\x1b[?2031h", "\x1b[?2031l"),
            ("\x1b[?1004h", "\x1b[?1004l"),
        ] {
            assert!(
                entered.contains(enabled),
                "{enabled:?} is missing from {entered:?}"
            );
            assert!(
                left.contains(disabled),
                "{enabled:?} was turned on but {disabled:?} never turned it off: {left:?}"
            );
        }
    }
    /// Any-motion tracking floods the input with the pointer's every move, so
    /// it is asked for only while a list on screen follows the pointer, and
    /// the terminal hears only of a change.
    #[test]
    fn pointer_motion_is_reported_only_while_a_list_follows_the_pointer() {
        let mut output = AnsiTranscript(String::new());
        let mut motion = PointerMotion::default();
        for wanted in [false, true, true, false, false] {
            motion
                .follow(wanted, &mut output)
                .expect("an ANSI transcript never fails to record");
        }
        assert_eq!(
            output.0, "\x1b[?1003h\x1b[?1003l\x1b[?1000h\x1b[?1002h",
            "a terminal keeping one mouse tracking mode drops button reporting \
             with motion reporting, so it is asked for again"
        );

        let left = AnsiTranscript::record(leave_terminal_display);
        assert!(
            left.contains("\x1b[?1003l"),
            "leaving the display stops motion reporting whether or not it was asked for"
        );
    }

    /// Pins the input feature sequences every supported platform receives.
    #[test]
    fn terminal_input_capabilities_enable_mouse_and_modified_key_reporting() {
        let mut enabled = String::new();
        EnableMouseButtonReporting
            .write_ansi(&mut enabled)
            .expect("format mouse reporting command");
        PushModifiedKeyReporting
            .write_ansi(&mut enabled)
            .expect("format modified key reporting command");
        assert!(
            enabled.contains("\x1b[?1000h"),
            "mouse capture was not enabled"
        );
        assert!(
            enabled.contains("\x1b[>1u"),
            "modified key reporting was not enabled"
        );

        let mut disabled = String::new();
        PopModifiedKeyReporting
            .write_ansi(&mut disabled)
            .expect("format modified key restoration command");
        DisableMouseButtonReporting
            .write_ansi(&mut disabled)
            .expect("format mouse reporting restoration command");
        assert!(
            disabled.contains("\x1b[?1000l"),
            "mouse capture was not disabled"
        );
        assert!(
            disabled.contains("\x1b[<1u"),
            "modified key reporting was not restored"
        );
    }

    #[test]
    fn a_feature_the_terminal_cannot_support_is_not_fatal() {
        let unsupported =
            std::io::Error::new(std::io::ErrorKind::Unsupported, "no keyboard enhancement");
        ignore_unsupported(Err(unsupported)).expect("an unsupported feature is not an error");
    }

    #[test]
    fn a_failure_other_than_an_unsupported_feature_still_propagates() {
        let broken = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the terminal went away");
        let error = ignore_unsupported(Err(broken)).expect_err("a broken terminal is fatal");
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }

    /// The owned Windows reader consumes VT bytes, so input features must ask
    /// Windows Terminal for the same ANSI reports used on Unix.
    #[cfg(windows)]
    #[test]
    fn input_features_use_virtual_terminal_sequences_on_windows() {
        assert!(
            EnableMouseButtonReporting.is_ansi_code_supported(),
            "mouse reporting did not use the VT input stream"
        );
        assert!(
            DisableMouseButtonReporting.is_ansi_code_supported(),
            "mouse reporting restoration did not use the VT input stream"
        );
        assert!(
            PushModifiedKeyReporting.is_ansi_code_supported(),
            "modified-key reporting did not use the VT input stream"
        );
        assert!(
            PopModifiedKeyReporting.is_ansi_code_supported(),
            "modified-key restoration did not use the VT input stream"
        );
    }
}

#[cfg(test)]
mod reconnect_grace_tests {
    use std::time::Duration;

    use crate::{
        managed_client::ManagedEvent,
        protocol::Outlook,
        tui::state::{Application, ApplicationEvent},
    };

    /// One loss is owed one grace. A recovery goes on retrying long after
    /// its grace has been spent, and every attempt reaches the Application as
    /// an event: if each of those asked the runtime for another grace, an
    /// idle Client would be woken forever and a loss taken off the frame
    /// would be put back on by the next one to come due.
    #[test]
    fn a_grace_is_owed_once_however_long_the_recovery_goes_on() {
        let mut application = Application::default();
        let recovering = |attempt| {
            ApplicationEvent::Managed(ManagedEvent::Recovering(
                crate::managed_client::RecoveryStatus {
                    attempt,
                    retry_in: Duration::from_millis(1),
                    unreachable: None,
                },
            ))
        };

        application
            .handle_event(recovering(1))
            .expect("lose the local server");
        assert_eq!(
            application.origins_awaiting_grace(),
            [Outlook::Local].into(),
            "a fresh loss is owed its grace"
        );

        application
            .handle_event(ApplicationEvent::ReconnectGraceElapsed(Outlook::Local))
            .expect("serve the grace");

        // Every further attempt of the same recovery asks for nothing.
        for attempt in 2..5 {
            application
                .handle_event(recovering(attempt))
                .expect("go on retrying");
            assert!(
                application.origins_awaiting_grace().is_empty(),
                "attempt {attempt} asked again for a grace already served"
            );
        }

        // Answering and losing it again is a new loss, owed a grace of its own.
        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::RemoteRecovered))
            .expect("answer again");
        application
            .handle_event(recovering(1))
            .expect("lose the local server afresh");
        assert_eq!(
            application.origins_awaiting_grace(),
            [Outlook::Local].into(),
            "a fresh loss is owed a grace of its own"
        );
    }
}

#[cfg(test)]
mod caret_blink_tests {
    use std::time::{Duration, Instant};

    use super::sync_caret_blink;

    #[tokio::test]
    async fn one_wakeup_is_kept_for_the_carets_next_blink() {
        let now = Instant::now();
        let (soon, later) = (
            now + Duration::from_secs(60),
            now + Duration::from_secs(120),
        );
        let mut armed = None;

        sync_caret_blink(&mut armed, Some(later));
        assert_eq!(armed.as_ref().map(|(deadline, _)| *deadline), Some(later));

        // The reader is back in the window, or a caret came into view, with
        // a blink due sooner than the one armed.
        sync_caret_blink(&mut armed, Some(soon));
        assert_eq!(armed.as_ref().map(|(deadline, _)| *deadline), Some(soon));

        // Typing puts the blink off; the wakeup already armed still fires,
        // so a blink that came due unseen is never skipped.
        sync_caret_blink(&mut armed, Some(later));
        assert_eq!(armed.as_ref().map(|(deadline, _)| *deadline), Some(soon));

        sync_caret_blink(&mut armed, None);
        assert!(armed.is_none(), "a caret that will not blink wakes nothing");
    }
}

#[cfg(test)]
mod thumbnail_tests {
    use std::io::Cursor;

    use image::{DynamicImage, ImageFormat, RgbaImage};
    use shaman_client_runtime::Client as _;

    use crate::{
        protocol::{AttachmentId, Outlook},
        terminal::{CellSize, GraphicsProtocol},
        tui::{
            attachment_preview::{AttachmentPreviews, AttachmentRows, PreviewMode, PreviewScope},
            text_binding::TextBindings,
        },
    };

    use super::{ThumbnailAsk, TuiClient};

    const CELL: CellSize = CellSize {
        width: 10,
        height: 20,
    };

    const ASK: ThumbnailAsk = ThumbnailAsk {
        cell_size: CELL,
        protocol: GraphicsProtocol::Kitty,
    };

    fn png() -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(RgbaImage::new(30, 30))
            .write_to(&mut bytes, ImageFormat::Png)
            .expect("encode the fixture PNG");
        bytes.into_inner()
    }

    /// The bytes the runtime hands over become a thumbnail at the cell asked
    /// for, and bytes that are no image a failure, which leaves the dimmed
    /// line standing.
    #[test]
    fn fetched_bytes_become_a_thumbnail_and_undecodable_ones_a_failure() {
        let thumbnail = TuiClient::drawable(&ASK, png()).expect("a PNG makes a thumbnail");
        assert_eq!((thumbnail.columns(), thumbnail.rows()), (12, 6));

        assert!(TuiClient::drawable(&ASK, b"\x89PNG\r\n\x1a\ntruncated".to_vec()).is_err());
    }

    /// Switching scope gives up the fetch asked for the scope left: the
    /// runtime keeps only the fetches the TUI says it still awaits.
    #[test]
    fn switching_scope_gives_up_the_fetch_asked_for_the_scope_left() {
        let strips = PreviewMode::Strips {
            cell_size: CELL,
            protocol: GraphicsProtocol::Kitty,
        };
        let mut previews = AttachmentPreviews::default();
        previews.hold_for(PreviewScope::default(), strips);
        let mut bindings = TextBindings::default();
        bindings.bind_attachment(
            0..9,
            AttachmentId::new("screenshot-hash"),
            "[Image 1]".to_owned(),
        );
        let AttachmentRows::Strip(strip) = previews.rows(&bindings, |_| None) else {
            panic!("previews on present a strip");
        };
        previews.begin_frame();
        previews.want(&strip);
        let (request, ..) = previews
            .take_fetch()
            .expect("a strip in view asks for its thumbnail");

        assert_eq!(
            previews.awaited(),
            [request].into(),
            "a fetch the open session still waits on runs on"
        );

        previews.hold_for(
            PreviewScope::Landing(Outlook::Remote("studio".to_owned())),
            strips,
        );
        assert!(previews.awaited().is_empty(), "the scope left awaits none");
    }

    #[test]
    fn visual_still_decode_for_preencodes_valid_png_and_refuses_corrupt_bytes() {
        use crate::tui::visual_preview::{VisualDecodeTarget, VisualStill};

        for protocol in [
            GraphicsProtocol::Kitty,
            GraphicsProtocol::Iterm2,
            GraphicsProtocol::Sixel,
        ] {
            let target = VisualDecodeTarget {
                columns: 12,
                rows: 6,
                cell_size: CELL,
                protocol,
            };
            assert!(
                VisualStill::decode_for(&png(), target).is_ok(),
                "valid PNG decodes and pre-encodes for {protocol}"
            );
            assert!(
                VisualStill::decode_for(b"\x89PNG\r\n\x1a\ntruncated", target).is_err(),
                "corrupt PNG fails cleanly for {protocol}"
            );
        }
    }
}

#[cfg(test)]
mod ready_event_tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        time::Duration,
    };

    use axum::{http::StatusCode, response::IntoResponse};
    use futures_util::{StreamExt, stream};

    use shaman_client_runtime::{Event, RuntimeEvent};

    use super::{
        Application, ClipboardContent, ClipboardDelivery, ControlFlow, Exit, NativeClipboardSink,
        RunLoop, SESSION_EVENT_BATCH, TerminalInput,
    };
    use crate::{
        managed_client::{ManagedClient, ManagedEvent, SessionEvent, SessionSubscription},
        protocol::{
            ModelAvailability, Outlook, SESSION_ERROR_CODE_HEADER, SESSION_SNAPSHOT_EVENT, Session,
            SessionChange, SessionDeleted, SessionError, SessionErrorCode, SessionId,
            SessionReference, SessionRevision, SessionSnapshot, SessionStatus, SessionTimestamp,
            SessionUpdate, Workspace,
        },
        tui::{ApplicationEvent, ApplicationTransition, ModelListRequest, composer::DraftKey},
    };

    /// A clipboard nothing in these tests copies to.
    struct NoClipboard;

    impl NativeClipboardSink for NoClipboard {
        fn copy(&mut self, _: &ClipboardContent, completed: impl FnOnce(bool) + Send + 'static) {
            completed(false);
        }
    }

    /// A run loop around `application` whose client reaches no Server, for a
    /// test of what the loop does with events already in hand.
    fn offline_run_loop(application: Application) -> RunLoop {
        run_loop_reaching(application, ManagedClient::offline())
    }

    /// A run loop around `application` whose client reaches `client`'s Server.
    fn run_loop_reaching(application: Application, client: ManagedClient) -> RunLoop {
        let mut run = RunLoop::new(application, client);
        run.needs_redraw = false;
        run
    }

    /// A run loop with an idle Session open whose Prompt Cache, kept five
    /// minutes, lapses `ahead_ms` after the moment its Session clock, `wall`,
    /// reads, so its final stretch is the last minute.
    fn lapsing_run_loop(
        workspace: &std::path::Path,
        wall: Arc<AtomicU64>,
        ahead_ms: u64,
    ) -> RunLoop {
        let mut snapshot = streamed_snapshot(workspace);
        snapshot.session.prompt_cache = Some(crate::protocol::PromptCache {
            lapses_at: SessionTimestamp(wall.load(Ordering::SeqCst) + ahead_ms),
            written_in: None,
            written_by: crate::protocol::ModelId::new("gpt-fixture"),
            lifetime_ms: Some(300_000),
            write_price: crate::protocol::CacheWritePrice::Default,
            prompt_limit_tokens: None,
            lapse_penalty: None,
            compaction_due_at: None,
        });
        let mut application = Application::new(workspace, Default::default())
            .with_session_clock(move || SessionTimestamp(wall.load(Ordering::SeqCst)));
        application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("open the session");
        let mut run = offline_run_loop(application);
        run.needs_redraw = false;
        run
    }

    /// What the frame draws above the composer of the run loop's Session:
    /// the countdown's figure, the countdown to a scheduled Compaction, the
    /// cold line, or none of them.
    fn composer_top(run: &RunLoop) -> Option<String> {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24)).unwrap();
        terminal
            .draw(|frame| run.application.render(frame))
            .expect("draw the frame");
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|row| {
                (0..buffer.area.width)
                    .map(|column| buffer[(column, row)].symbol())
                    .collect::<String>()
            })
            .find_map(|row| {
                if let Some((_, figure)) = row.split_once("Prompt cache lapses in ") {
                    Some(figure.trim().to_owned())
                } else if let Some((_, figure)) = row.split_once("Compacting in ") {
                    Some(format!("compacting {}", figure.trim()))
                } else {
                    row.contains("Prompt cache lapsed")
                        .then(|| "lapsed".to_owned())
                }
            })
    }

    /// Sleeps the run loop until its line above the composer is to change,
    /// the wall clock keeping pace, and answers how long that took.
    async fn wait_for_the_line(run: &mut RunLoop, wall: &AtomicU64) -> Duration {
        let wait = run
            .composer_top_change
            .as_ref()
            .map(|(moment, _)| moment.0 - wall.load(Ordering::SeqCst))
            .expect("a wakeup is armed");
        let started = tokio::time::Instant::now();
        wall.fetch_add(wait, Ordering::SeqCst);
        super::wait_for_composer_top_change(&mut run.composer_top_change).await;
        let slept = started.elapsed();
        let _ = run.wake_for_composer_top_change();
        slept
    }

    /// One pass of the run loop around a frame, as it runs them: the check
    /// before drawing, the frame, which records what it laid out, and the
    /// sync after it. Answers what the frame drew above the composer.
    fn pass(run: &mut RunLoop) -> Option<String> {
        run.redraw_passed_composer_top_change();
        let drawn = composer_top(run);
        run.needs_redraw = false;
        run.sync_composer_top_change();
        drawn
    }

    /// How long the run loop's wakeup for the line above the composer sleeps
    /// on the monotonic clock from now, and None where none is armed.
    fn armed_wait(run: &RunLoop) -> Option<Duration> {
        run.composer_top_change
            .as_ref()
            .map(|(_, wakeup)| wakeup.deadline() - tokio::time::Instant::now())
    }

    /// Applies `change` to the run loop's open Session at its next revision.
    fn update(run: &mut RunLoop, change: SessionChange) {
        let snapshot = run
            .application
            .state
            .model
            .open()
            .projection()
            .expect("a session is open")
            .snapshot();
        let update = SessionUpdate {
            session_id: snapshot.session.id,
            revision: SessionRevision(snapshot.revision.0 + 1),
            changes: vec![change],
        };
        run.application
            .handle_event(ApplicationEvent::Session(SessionEvent::Updated(update)))
            .expect("the update applies");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pending_compaction_redraws_once_a_second_until_it_falls_due_and_then_the_lapse_does()
    {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        // Due two minutes before a lapse three minutes off: its countdown
        // stands from the start.
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 180_000);
        let due_at = SessionTimestamp(wall.load(Ordering::SeqCst) + 60_000);
        let mut cache = run
            .application
            .state
            .model
            .open()
            .projection()
            .expect("a session is open")
            .snapshot()
            .session
            .prompt_cache
            .clone()
            .expect("the session has a prompt cache");
        cache.compaction_due_at = Some(due_at);
        update(
            &mut run,
            SessionChange::PromptCacheChanged {
                prompt_cache: Some(cache),
            },
        );
        assert_eq!(pass(&mut run).as_deref(), Some("compacting 1:00"));

        for left in (1..60).rev() {
            assert_eq!(
                wait_for_the_line(&mut run, &wall).await,
                Duration::from_secs(1)
            );
            assert!(run.needs_redraw);
            assert_eq!(pass(&mut run), Some(format!("compacting 0:{left:02}")));
        }
        assert_eq!(
            wait_for_the_line(&mut run, &wall).await,
            Duration::from_secs(1)
        );
        assert!(run.needs_redraw, "its moment is drawn with no input");
        assert_eq!(
            pass(&mut run),
            None,
            "nothing begun, it reads neither 0:00 nor on past it"
        );
        assert_eq!(
            armed_wait(&run),
            Some(Duration::from_secs(60)),
            "the next wakeup is the lapse's final stretch"
        );
        assert_eq!(
            wait_for_the_line(&mut run, &wall).await,
            Duration::from_secs(60)
        );
        assert_eq!(pass(&mut run).as_deref(), Some("1:00"));
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_loop_first_wakes_when_the_final_stretch_begins() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 90_000);
        assert_eq!(pass(&mut run), None);

        assert_eq!(
            wait_for_the_line(&mut run, &wall).await,
            Duration::from_secs(30),
            "nothing wakes the loop before the countdown comes to stand"
        );
        assert!(run.needs_redraw, "the countdown is drawn with no input");
        assert_eq!(pass(&mut run).as_deref(), Some("1:00"));
    }

    #[tokio::test(start_paused = true)]
    async fn the_countdown_redraws_once_a_second_until_the_lapse_and_then_never() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 60_000);
        assert_eq!(pass(&mut run).as_deref(), Some("1:00"));

        for left in (1..60).rev() {
            assert_eq!(
                wait_for_the_line(&mut run, &wall).await,
                Duration::from_secs(1)
            );
            assert!(run.needs_redraw);
            assert_eq!(pass(&mut run), Some(format!("0:{left:02}")));
        }
        assert_eq!(
            wait_for_the_line(&mut run, &wall).await,
            Duration::from_secs(1)
        );
        assert!(run.needs_redraw, "the lapse is drawn with no input");
        assert_eq!(pass(&mut run).as_deref(), Some("lapsed"));
        assert!(
            run.composer_top_change.is_none(),
            "nothing more to wake for"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_wakeup_after_a_suspend_reads_the_wall_clock_afresh() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 50_000);
        assert_eq!(pass(&mut run).as_deref(), Some("0:50"));

        // The laptop sleeps for half a minute within the second the wakeup
        // waits: the wall clock moves on by both while the monotonic wakeup
        // counts only the second.
        wall.fetch_add(31_000, Ordering::SeqCst);
        let started = tokio::time::Instant::now();
        super::wait_for_composer_top_change(&mut run.composer_top_change).await;
        assert_eq!(started.elapsed(), Duration::from_secs(1));
        let _ = run.wake_for_composer_top_change();
        assert!(run.needs_redraw);
        assert_eq!(pass(&mut run).as_deref(), Some("0:19"));
        assert_eq!(
            armed_wait(&run),
            Some(Duration::from_secs(1)),
            "the count goes on from the wall clock's second"
        );

        // A longer sleep carries it past the lapse.
        wall.fetch_add(60_000, Ordering::SeqCst);
        super::wait_for_composer_top_change(&mut run.composer_top_change).await;
        let _ = run.wake_for_composer_top_change();
        assert!(run.needs_redraw);
        assert_eq!(pass(&mut run).as_deref(), Some("lapsed"));
        assert!(run.composer_top_change.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_suspend_before_the_final_stretch_moves_its_first_wakeup_by_the_wall_clock() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 300_000);
        assert_eq!(pass(&mut run), None);
        assert_eq!(armed_wait(&run), Some(Duration::from_secs(240)));

        // Ten seconds in, the lid closes for a hundred: the wall clock moves
        // on by them while the monotonic wakeup does not.
        tokio::time::advance(Duration::from_secs(10)).await;
        wall.fetch_add(110_000, Ordering::SeqCst);
        // Ten seconds after the lid opens, a key is pressed.
        tokio::time::advance(Duration::from_secs(10)).await;
        wall.fetch_add(10_000, Ordering::SeqCst);
        assert_eq!(pass(&mut run), None);
        assert_eq!(
            armed_wait(&run),
            Some(Duration::from_secs(120)),
            "the event re-arms the wakeup by the wall clock"
        );

        assert_eq!(
            wait_for_the_line(&mut run, &wall).await,
            Duration::from_secs(120)
        );
        assert_eq!(pass(&mut run).as_deref(), Some("1:00"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lapse_passed_before_its_wakeup_is_drawn_by_the_next_frame() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 90_000);
        assert_eq!(pass(&mut run), None);
        // A suspend moves the wall clock past the moment while the sleep
        // stands still. The next event, whatever it is and though it draws
        // nothing of its own, is followed by a frame drawing the lapse.
        wall.fetch_add(95_000, Ordering::SeqCst);
        run.redraw_passed_composer_top_change();
        assert!(run.needs_redraw, "the frame after the event is drawn");
        assert_eq!(pass(&mut run).as_deref(), Some("lapsed"));
        assert!(run.composer_top_change.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wakeup_that_comes_early_draws_nothing_and_waits_for_the_rest() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 30_000);
        assert_eq!(pass(&mut run).as_deref(), Some("0:30"));

        // The wall clock gains only half of the second the wakeup sleeps.
        wall.fetch_add(500, Ordering::SeqCst);
        super::wait_for_composer_top_change(&mut run.composer_top_change).await;
        let _ = run.wake_for_composer_top_change();
        assert!(!run.needs_redraw, "nothing on screen has changed");
        run.redraw_passed_composer_top_change();
        assert!(!run.needs_redraw);
        run.sync_composer_top_change();
        assert_eq!(armed_wait(&run), Some(Duration::from_millis(500)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wall_clock_stepped_back_out_of_the_final_stretch_takes_the_countdown_down() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 30_000);
        assert_eq!(pass(&mut run).as_deref(), Some("0:30"));

        // The wall clock is set back a minute while the wakeup sleeps its
        // second, which leaves the lapse ninety seconds off once it comes.
        wall.fetch_sub(60_000, Ordering::SeqCst);
        wall.fetch_add(1_000, Ordering::SeqCst);
        super::wait_for_composer_top_change(&mut run.composer_top_change).await;
        let _ = run.wake_for_composer_top_change();
        assert!(
            run.needs_redraw,
            "the countdown on screen is no longer true"
        );
        assert_eq!(pass(&mut run), None);
        assert_eq!(
            armed_wait(&run),
            Some(Duration::from_secs(29)),
            "the next wakeup is the final stretch's start, by the wall clock"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_lapse_as_far_off_as_a_timestamp_reaches_arms_its_wakeup_without_overflow() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let ahead = u64::MAX - wall.load(Ordering::SeqCst);
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), ahead);
        assert_eq!(pass(&mut run), None);
        assert!(run.composer_top_change.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_going_working_mid_countdown_stands_the_wakeup_down_until_it_is_idle() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 30_000);
        assert_eq!(pass(&mut run).as_deref(), Some("0:30"));

        update(
            &mut run,
            SessionChange::SessionWorkingChanged {
                working_since: Some(SessionTimestamp(wall.load(Ordering::SeqCst))),
            },
        );
        assert_eq!(pass(&mut run), None);
        assert!(
            run.composer_top_change.is_none(),
            "a working session wakes nothing"
        );

        tokio::time::advance(Duration::from_secs(5)).await;
        wall.fetch_add(5_000, Ordering::SeqCst);
        update(
            &mut run,
            SessionChange::SessionWorkingChanged {
                working_since: None,
            },
        );
        assert_eq!(pass(&mut run).as_deref(), Some("0:25"));
        assert_eq!(armed_wait(&run), Some(Duration::from_secs(1)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lapse_moved_or_dropped_mid_countdown_moves_or_drops_the_wakeup() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 30_000);
        assert_eq!(pass(&mut run).as_deref(), Some("0:30"));

        update(
            &mut run,
            SessionChange::PromptCacheChanged {
                prompt_cache: Some(crate::protocol::PromptCache {
                    lapses_at: SessionTimestamp(wall.load(Ordering::SeqCst) + 300_000),
                    written_in: None,
                    written_by: crate::protocol::ModelId::new("gpt-fixture"),
                    lifetime_ms: Some(300_000),
                    write_price: crate::protocol::CacheWritePrice::Default,
                    prompt_limit_tokens: None,
                    lapse_penalty: None,
                    compaction_due_at: None,
                }),
            },
        );
        assert_eq!(pass(&mut run), None);
        assert_eq!(
            armed_wait(&run),
            Some(Duration::from_secs(240)),
            "the countdown starts afresh with the new final stretch"
        );

        update(
            &mut run,
            SessionChange::PromptCacheChanged { prompt_cache: None },
        );
        assert_eq!(pass(&mut run), None);
        assert!(run.composer_top_change.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn opening_another_session_arms_the_wakeup_for_its_line() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 30_000);
        assert_eq!(pass(&mut run).as_deref(), Some("0:30"));

        let mut other = streamed_snapshot(workspace.path());
        other.session.prompt_cache = Some(crate::protocol::PromptCache {
            lapses_at: SessionTimestamp(wall.load(Ordering::SeqCst) + 90_000),
            written_in: None,
            written_by: crate::protocol::ModelId::new("gpt-fixture"),
            lifetime_ms: Some(300_000),
            write_price: crate::protocol::CacheWritePrice::Default,
            prompt_limit_tokens: None,
            lapse_penalty: None,
            compaction_due_at: None,
        });
        run.application
            .handle_event(ApplicationEvent::SessionAttached(other))
            .expect("open the other session");
        assert_eq!(pass(&mut run), None);
        assert_eq!(armed_wait(&run), Some(Duration::from_secs(30)));

        let mut quiet = streamed_snapshot(workspace.path());
        quiet.session.prompt_cache = None;
        run.application
            .handle_event(ApplicationEvent::SessionAttached(quiet))
            .expect("open a session with no prompt cache");
        assert_eq!(pass(&mut run), None);
        assert!(run.composer_top_change.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn no_wakeup_is_armed_while_usage_metrics_cover_the_session() {
        let workspace = tempfile::tempdir().expect("create a workspace");
        let wall = Arc::new(AtomicU64::new(1_800_000_000_000));
        let mut run = lapsing_run_loop(workspace.path(), wall.clone(), 30_000);
        assert_eq!(pass(&mut run).as_deref(), Some("0:30"));

        run.application
            .handle_event(ApplicationEvent::Command(
                crate::tui::CommandId::InvokeSemantic(crate::tui::SemanticCommandId::MetricsShow),
            ))
            .expect("open usage metrics");
        assert_eq!(pass(&mut run), None);
        assert!(
            run.composer_top_change.is_none(),
            "a countdown nobody can see wakes nothing"
        );

        tokio::time::advance(Duration::from_secs(10)).await;
        wall.fetch_add(10_000, Ordering::SeqCst);
        run.application
            .handle_event(ApplicationEvent::Command(
                crate::tui::CommandId::InvokeSemantic(crate::tui::SemanticCommandId::MetricsClose),
            ))
            .expect("close usage metrics");
        assert_eq!(pass(&mut run).as_deref(), Some("0:20"));
        assert_eq!(armed_wait(&run), Some(Duration::from_secs(1)));
    }

    /// An idle Session at its first revision with nothing in it.
    fn streamed_snapshot(workspace: &std::path::Path) -> SessionSnapshot {
        SessionSnapshot {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            title: String::new(),
            title_pending: false,
            icon: None,
            session: Session {
                pending_move: None,
                checkout: None,
                context_fill: None,
                prompt_cache: None,
                id: SessionId::new(),
                execution_directory: crate::protocol::ExecutionDirectory {
                    path: workspace.to_owned(),
                },
                workspace: Workspace::directory(workspace.to_owned()),
                agent_selection: None,
                agent_selection_availability: ModelAvailability::Available,
                approval_posture: None,
                status: SessionStatus::Idle,
                working_since: None,
                monitoring_since: None,
                parent: None,
                remote_parent: None,
            },
            revision: SessionRevision::INITIAL,
            prompts: Vec::new(),
            turns: Vec::new(),
            messages: Vec::new(),
            activities: Vec::new(),
            transcript: Vec::new(),
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: SessionRevision(0),
            watches: Vec::new(),
            waiting_on_subagents: None,
            current_model: None,
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            attachments: Vec::new(),
            queued_delegations: 0,
        }
    }

    /// Opens a subscription on `run` that already holds `snapshot` and then
    /// `deltas` small changes after it, each the next revision and each
    /// naming the revision it is, so the order they land in can be read off
    /// the Session: a change landing out of order fails outright. The stream
    /// stays open for as long as the returned sender is held.
    fn queue_stream(
        run: &mut RunLoop,
        snapshot: SessionSnapshot,
        deltas: u64,
    ) -> tokio::sync::mpsc::Sender<Result<SessionEvent, crate::managed_client::SessionStreamError>>
    {
        let session_id = snapshot.session.id;
        let held = usize::try_from(deltas).expect("a test-sized stream") + 1;
        let (events, subscription) = SessionSubscription::fed_by(held);
        events
            .try_send(Ok(SessionEvent::snapshot(snapshot)))
            .expect("queue the snapshot");
        for revision in 2..=deltas + 1 {
            events
                .try_send(Ok(SessionEvent::Updated(SessionUpdate {
                    session_id,
                    revision: SessionRevision(revision),
                    changes: vec![SessionChange::TitleChanged {
                        title: format!("revision {revision}"),
                        title_pending: false,
                        icon: None,
                    }],
                })))
                .expect("queue a delta");
        }
        run.runtime.adopt_for_tests(subscription);
        events
    }

    /// The next event of the run loop's Session stream, taken as the runtime
    /// takes it, until it holds no stream.
    async fn next_session_event(
        run: &mut RunLoop,
    ) -> Option<shaman_client_runtime::Handed<super::TuiClient>> {
        tokio::time::timeout(
            Duration::from_secs(10),
            run.runtime.next_session_event_for_tests(),
        )
        .await
        .expect("the stream hears of the deletion")
        .expect("a session's deletion does not end the client")
    }

    /// The revision the open Session has reached, and the title it last took.
    fn landed(run: &RunLoop) -> (SessionRevision, String) {
        let snapshot = run
            .application
            .state
            .model
            .open()
            .projection()
            .expect("the snapshot landed")
            .snapshot();
        (snapshot.revision, snapshot.title.clone())
    }

    fn no_input() -> stream::Pending<std::io::Result<TerminalInput>> {
        stream::pending()
    }

    /// Onboarding's re-check of every Provider is the Client's own Server's
    /// and runs beside the one Model catalog listing the picker waits on —
    /// a Remote's, while one is viewed — rather than in its place, so that
    /// listing is neither superseded nor cancelled and still settles.
    #[tokio::test]
    async fn a_providers_recheck_leaves_the_model_listing_in_flight_alone() {
        let mut run = offline_run_loop(Application::default());
        let listing = ModelListRequest::new(1, Outlook::Remote("studio".to_owned()));
        run.runtime.client_mut_for_tests().listing_models =
            Some((listing.clone(), tokio::spawn(std::future::pending())));

        let _ = run.dispatch_transition(ApplicationTransition::RecheckProviders {
            recheck: uuid::Uuid::new_v4(),
        });

        let (in_flight, task) = run
            .runtime
            .client_for_tests()
            .listing_models
            .as_ref()
            .expect("the picker's listing is still in flight");
        assert_eq!(in_flight, &listing, "and is the one the picker asked for");
        assert!(!task.is_finished(), "which nothing cancelled");
    }

    /// Stands in for the Server of a Session deleted once it has been read:
    /// the first subscription hears its snapshot and then the stream ends,
    /// and every one after that hears what a Server says of a Session it no
    /// longer holds. Answers the base URL it serves at.
    async fn server_of_a_session_deleted_after(snapshot: &SessionSnapshot) -> String {
        let first_answer = format!(
            "event: {SESSION_SNAPSHOT_EVENT}\nid: {}\ndata: {}\n\n",
            snapshot.revision.0,
            serde_json::to_string(snapshot).expect("encode the snapshot"),
        );
        let opened = Arc::new(AtomicBool::new(false));
        let app = axum::Router::new().fallback(move || {
            let opened = opened.clone();
            let first_answer = first_answer.clone();
            async move {
                if opened.swap(true, Ordering::SeqCst) {
                    let error = SessionError::new(
                        SessionErrorCode::SessionNotFound,
                        "Session does not exist on this server instance",
                    );
                    (
                        StatusCode::NOT_FOUND,
                        [(SESSION_ERROR_CODE_HEADER, error.code.wire_name())],
                        axum::Json(error),
                    )
                        .into_response()
                } else {
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                        first_answer,
                    )
                        .into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback listener");
        let base_url = format!(
            "http://{}",
            listener.local_addr().expect("read the bound address")
        );
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve the stand-in");
        });
        base_url
    }

    /// A deleted Session's stream ends as the catalog hears of the deletion,
    /// and reconnecting learns of it directly. That can come first: while the
    /// loop is held up, or for a Subagent's Session, whose going with its
    /// parent no catalog announces. Either way the Session has ended, which is
    /// no reason for the client to.
    #[tokio::test]
    async fn a_session_found_deleted_by_its_stream_ends_the_session_and_not_the_client() {
        let workspace = tempfile::tempdir().unwrap();
        let snapshot = streamed_snapshot(workspace.path());
        let session_id = snapshot.session.id;
        let mut run = run_loop_reaching(
            Application::default(),
            ManagedClient::reaching(&server_of_a_session_deleted_after(&snapshot).await),
        );
        run.application
            .handle_event(ApplicationEvent::SessionAttached(snapshot))
            .expect("open the session");
        let subscription = run
            .runtime
            .managed_for_tests()
            .attach_session(session_id)
            .await
            .expect("attach the session");
        run.runtime.adopt_for_tests(subscription);

        while let Some(handed) = next_session_event(&mut run).await {
            let step = run
                .receive(Some(handed.ticket), handed.event)
                .expect("a session's deletion does not end the client");
            assert_eq!(step, ControlFlow::Continue(()));
        }

        assert!(
            run.application.state.model.open().projection().is_none(),
            "the session ended"
        );
        assert_eq!(
            run.application.state.model.composer_line(),
            Some("Session ended because it was deleted"),
            "and the reader is told why"
        );

        // The catalog catches up afterwards, with nothing left to do.
        let step = run
            .receive(
                None,
                Event::Runtime(RuntimeEvent::Catalog {
                    origin: Outlook::Local,
                    event: ManagedEvent::SessionDeleted(SessionDeleted { session_id }),
                }),
            )
            .expect("the catalog's word of the deletion lands");
        assert_eq!(step, ControlFlow::Continue(()));
        assert_eq!(
            run.application.state.model.composer_line(),
            Some("Session ended because it was deleted"),
        );
    }

    /// A Session the reader has moved on from keeps its stream until the one
    /// they chose hydrates. Its deletion ends that stream and leaves the
    /// Session on screen alone.
    #[tokio::test]
    async fn a_session_left_behind_found_deleted_leaves_the_session_on_screen() {
        let workspace = tempfile::tempdir().unwrap();
        let left_behind = streamed_snapshot(workspace.path());
        let on_screen = streamed_snapshot(workspace.path());
        let on_screen_id = on_screen.session.id;
        let mut run = run_loop_reaching(
            Application::default(),
            ManagedClient::reaching(&server_of_a_session_deleted_after(&left_behind).await),
        );
        run.application
            .handle_event(ApplicationEvent::SessionAttached(on_screen))
            .expect("open the session");
        let mut subscription = run
            .runtime
            .managed_for_tests()
            .attach_session(left_behind.session.id)
            .await
            .expect("attach the session left behind");
        let hydration = subscription.next().await.expect("its snapshot arrives");
        assert!(hydration.is_ok(), "the session left behind was read once");
        run.runtime.adopt_for_tests(subscription);

        while let Some(handed) = next_session_event(&mut run).await {
            let step = run
                .receive(Some(handed.ticket), handed.event)
                .expect("a session's deletion does not end the client");
            assert_eq!(step, ControlFlow::Continue(()));
        }

        let open = run.application.state.model.open().projection();
        assert_eq!(
            open.map(|session| session.snapshot().session.id),
            Some(on_screen_id),
            "the session on screen stays"
        );
        assert_eq!(run.application.state.model.composer_line(), None);
    }

    /// A Remote says a Session is gone in the same words, through its proxy.
    #[tokio::test]
    async fn a_remote_sessions_deletion_reads_as_a_deletion() {
        let workspace = tempfile::tempdir().unwrap();
        let snapshot = streamed_snapshot(workspace.path());
        let session_id = snapshot.session.id;
        let client = ManagedClient::reaching(&server_of_a_session_deleted_after(&snapshot).await);
        let mut subscription = client
            .session_commands_for(Outlook::Remote("studio".to_owned()))
            .attach_session(session_id)
            .await
            .expect("attach the session");

        let hydration = subscription.next().await.expect("its snapshot arrives");
        assert!(hydration.is_ok(), "the session was read once");
        let error = tokio::time::timeout(Duration::from_secs(10), subscription.next())
            .await
            .expect("the stream hears of the deletion")
            .expect("the stream says why it ended")
            .expect_err("the session is gone");

        assert_eq!(error.deleted_session(), Some(session_id));
    }

    /// Settling goes to the runtime as the model's ask, and its answer leaves
    /// the Session the main view is on for a new one even while it is still
    /// on its way open; a Session settled elsewhere leaves the reader where
    /// they are.
    #[test]
    fn a_settle_is_asked_of_the_runtime_and_its_answer_leaves_a_session_on_its_way() {
        use shaman_client_model::entrance::{ClientEvent, ClientTransition, ReaderAct};
        use shaman_client_runtime::{Ask, RuntimeRequest};

        let mut run = offline_run_loop(Application::default());
        let opening = SessionReference::new(Outlook::Local, SessionId::new());
        let mut asks = Vec::new();
        run.asks_for(
            ApplicationTransition::SettleSession {
                session: opening.clone(),
                settled: true,
            },
            &mut asks,
        );
        assert!(
            matches!(
                asks.as_slice(),
                [Ask::Model(ClientTransition::SettleSession { session, settled: true })]
                    if *session == opening
            ),
            "{asks:?}"
        );

        run.application
            .state
            .model
            .apply(ClientEvent::Reader(ReaderAct::OpenSession(
                opening.clone(),
                std::time::Instant::now(),
            )))
            .expect("open the Session");
        assert!(
            run.application.session_reference().is_none(),
            "nothing of it has landed"
        );
        assert_eq!(run.application.session_route(), Some(opening.clone()));

        let mut exit = Exit::Now;
        let mut asks = Vec::new();
        let elsewhere = SessionReference::new(Outlook::Local, SessionId::new());
        run.receive_runtime(
            RuntimeEvent::SessionSettled { session: elsewhere },
            &mut asks,
            &mut exit,
        )
        .expect("take the answer");
        assert_eq!(run.application.session_route(), Some(opening.clone()));
        assert!(asks.is_empty(), "{asks:?}");

        run.receive_runtime(
            RuntimeEvent::SessionSettled { session: opening },
            &mut asks,
            &mut exit,
        )
        .expect("take the answer");
        assert_eq!(run.application.session_route(), None, "on the Landing");
        assert!(
            asks.iter()
                .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::LeaveSession))),
            "the opening is let go of: {asks:?}"
        );
    }

    /// A streaming Turn arrives as a run of small Session events. Every one
    /// already waiting when the loop wakes is applied, in the order it came,
    /// before the loop goes on to draw — one frame for the run, not one per
    /// event.
    #[tokio::test]
    async fn a_run_of_session_events_already_waiting_lands_in_one_frame() {
        let workspace = tempfile::tempdir().unwrap();
        let mut run = offline_run_loop(Application::default());
        let deltas = u64::try_from(SESSION_EVENT_BATCH).unwrap() - 1;
        let _events = queue_stream(&mut run, streamed_snapshot(workspace.path()), deltas);

        let step = run
            .take_ready_events(
                &mut no_input(),
                &mut Vec::new(),
                &mut NoClipboard,
                &mut ClipboardDelivery::default(),
            )
            .await
            .expect("apply the waiting run");

        assert_eq!(step, ControlFlow::Continue(()));
        let last = deltas + 1;
        assert_eq!(
            landed(&run),
            (SessionRevision(last), format!("revision {last}")),
            "every waiting event landed, in order"
        );
        assert!(run.needs_redraw, "the run is drawn by the one frame after");
        assert!(
            run.runtime
                .subscription_for_tests()
                .expect("the subscription stays open")
                .try_next()
                .is_none(),
            "nothing waiting is left for a later frame"
        );
    }

    /// A stream with more waiting than one frame takes cannot hold off the
    /// reader: a keypress made amid it is handled after at most one batch of
    /// Session events, in the same frame as they are, and the rest of the
    /// stream waits for the frames after.
    #[tokio::test]
    async fn a_keypress_amid_a_long_stream_waits_behind_at_most_one_batch() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let workspace = tempfile::tempdir().unwrap();
        let mut run = offline_run_loop(Application::default());
        let batch = u64::try_from(SESSION_EVENT_BATCH).unwrap();
        let _events = queue_stream(&mut run, streamed_snapshot(workspace.path()), 2 * batch);
        let mut input = stream::iter([Ok(TerminalInput::Event(Event::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        ))))])
        .chain(stream::pending());
        let mut take = async |run: &mut RunLoop| {
            run.take_ready_events(
                &mut input,
                &mut Vec::new(),
                &mut NoClipboard,
                &mut ClipboardDelivery::default(),
            )
            .await
            .expect("take what is waiting")
        };

        assert_eq!(take(&mut run).await, ControlFlow::Continue(()));
        assert_eq!(
            landed(&run),
            (SessionRevision(batch), format!("revision {batch}")),
            "one batch of the stream landed, in order"
        );
        let composer = run
            .application
            .state
            .model
            .open()
            .route()
            .cloned()
            .map_or(DraftKey::Landing, DraftKey::Session);
        assert_eq!(
            run.application.state.composers().text(composer),
            "x",
            "the keypress was handled in the same frame as the batch"
        );

        assert_eq!(take(&mut run).await, ControlFlow::Continue(()));
        assert_eq!(landed(&run).0, SessionRevision(2 * batch));
        assert_eq!(take(&mut run).await, ControlFlow::Continue(()));
        assert_eq!(
            landed(&run).0,
            SessionRevision(2 * batch + 1),
            "the rest of the stream lands in the frames after"
        );
    }

    /// A stream that ended with events still waiting gives up every one of
    /// them, in order, before its end is handled — and its end is handled as
    /// it is when it wakes the loop: the subscription goes, and a new one is
    /// asked for the Session still open. Input waiting behind it is handled
    /// in the same frame.
    #[tokio::test]
    async fn a_stream_ending_behind_waiting_events_lands_them_before_resubscribing() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let workspace = tempfile::tempdir().unwrap();
        let mut run = offline_run_loop(Application::default());
        drop(queue_stream(
            &mut run,
            streamed_snapshot(workspace.path()),
            3,
        ));
        let mut input = stream::iter([Ok(TerminalInput::Event(Event::Key(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE,
        ))))])
        .chain(stream::pending());

        let step = run
            .take_ready_events(
                &mut input,
                &mut Vec::new(),
                &mut NoClipboard,
                &mut ClipboardDelivery::default(),
            )
            .await
            .expect("take what is waiting");

        assert_eq!(step, ControlFlow::Continue(()));
        assert_eq!(
            landed(&run),
            (SessionRevision(4), "revision 4".to_owned()),
            "every event the stream sent before ending landed, in order"
        );
        assert!(
            run.runtime.subscription_for_tests().is_none(),
            "the ended stream is let go"
        );
        let open = run
            .application
            .session_reference()
            .expect("the session is still open");
        assert_eq!(
            run.runtime.subscribing_for_tests(),
            Some(&open),
            "a new subscription is asked for the session still open"
        );
        let composer = run
            .application
            .state
            .model
            .open()
            .route()
            .cloned()
            .map_or(DraftKey::Landing, DraftKey::Session);
        assert_eq!(
            run.application.state.composers().text(composer),
            "x",
            "input waiting behind the ended stream is still handled"
        );
    }

    /// An event that ends the run still ends it when it comes amid others
    /// taken into one frame: input closing stops the loop, after the Session
    /// events already waiting have landed.
    #[tokio::test]
    async fn input_closing_amid_a_run_still_ends_the_run() {
        let workspace = tempfile::tempdir().unwrap();
        let mut run = offline_run_loop(Application::default());
        let _events = queue_stream(&mut run, streamed_snapshot(workspace.path()), 3);

        let step = run
            .take_ready_events(
                &mut stream::empty(),
                &mut Vec::new(),
                &mut NoClipboard,
                &mut ClipboardDelivery::default(),
            )
            .await
            .expect("take what is waiting");

        assert_eq!(step, ControlFlow::Break(Exit::Now));
        assert_eq!(landed(&run).0, SessionRevision(4));
    }
}
