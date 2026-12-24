//! Interactive `shaman serve pair` terminal guide for experimental interactive
//! pairing (`shaman-interactive/1`, ADR-0118, #1144).
//!
//! Runs on the invite-issuing serving server (`D`) in an interactive terminal
//! (locally or over authenticated SSH with a PTY). Refuses non-interactive
//! execution cleanly without opening an attempt, enforces local
//! `interactive_pairing` opt-in, shows role, step, offered/selected relay, and
//! countdown, keeps malformed input local, clears displayed codes and secrets
//! on every exit, and offers immediate invite replacement on uncertain
//! delivery.

use std::{
    future::Future,
    io::{BufRead, IsTerminal as _, Write},
    pin::Pin,
    time::Duration,
};

use anyhow::Result;
use clap::Args;
use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    managed_client::{InteractiveDesktopStream, ManagedClient, ManagedClientConfig},
    pairing::relay::relay_address,
    protocol::{
        InviteOfferAnswer, InviteRelays, InviteText, OfferInviteRequest, Relay, RelayListing, Way,
        WayLeftOut,
        interactive_pairing::{
            CancelInteractiveRequest, InteractiveCode, InteractiveCodeSubmitError,
            InteractiveDesktopCancelAnswer, InteractiveDesktopCancelOutcome,
            InteractiveDesktopCloseReason, InteractiveDesktopState, InteractiveDesktopSubmitAnswer,
            InteractiveDesktopSubmitOutcome, InteractivePairingRole, OpenInteractiveDesktopRequest,
            SubmitInteractiveCodeRequest,
        },
    },
    relay_said::RelayWithheld,
};

use super::{
    BAD_COMMAND_LINE, FAILED, IDENTITY_STORE_ENV, INTERRUPTED, IdentityStrategyArg,
    InviteGrantArguments, SUCCESS, enforce_identity_strategy_arg, ensure_cli_identity_strategy,
    invite_refused, reach_server, say, serving_change_said, way_left_out_said,
};

/// Direct-transfer instruction shown on `D` (contains no peer-controlled text,
/// no button approval, no expected answer, and no remote success claim).
pub const DESKTOP_DIRECT_TRANSFER_INSTRUCTION: &str =
    "Transfer codes directly between your two intended Shaman screens only.";

/// Arguments for `shaman serve pair`.
#[derive(Args, Debug)]
pub struct PairArguments {
    /// Offers none of this machine's own addresses, for a relay-only invite.
    #[arg(long)]
    pub no_addresses: bool,
    /// Offers this relay, and among relays only those named; repeatable.
    /// Interactive pairing requires at least one canonical offered relay.
    #[arg(long, value_name = "ADDRESS")]
    pub relay: Vec<String>,
    /// Offers the host-only WSL way (Hyper-V / vsock) when WSL serving is enabled.
    #[arg(long)]
    pub wsl: bool,
    #[command(flatten)]
    pub grant: InviteGrantArguments,
    /// Requests an exact strategy (`hardware`, `hybrid` or `software`) when
    /// creating this server's identity for the first time.
    #[arg(long, value_enum)]
    pub identity: Option<IdentityStrategyArg>,
}

impl PairArguments {
    fn offer_request(&self) -> OfferInviteRequest {
        OfferInviteRequest {
            addresses: !self.no_addresses,
            relays: if self.relay.is_empty() {
                InviteRelays::Every
            } else {
                InviteRelays::Only(self.relay.clone())
            },
            wsl: self.wsl.then_some(true),
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            grant: self.grant.stated(),
        }
    }
}

/// One event read from the interactive terminal while waiting for user input.
pub(crate) enum TerminalInput {
    Line(Zeroizing<String>),
    Eof,
    Interrupted,
}

/// Terminal abstraction for `shaman serve pair` so local TTYs, authenticated
/// SSH PTYs, non-interactive pipes, and deterministic tests all drive the exact
/// same state machine.
pub(crate) trait PairTerminal: Send {
    /// Returns `true` only when BOTH input and display are attached to an
    /// interactive terminal (local TTY or authenticated SSH PTY).
    fn is_interactive(&self) -> bool;

    /// Writes a non-secret status or prompt line to the interactive screen.
    fn write_line(&mut self, line: &str);

    /// Writes the currently active `D -> L` verification code to the
    /// interactive screen (cleared via [`Self::clear_displayed_code`] as soon
    /// as the attempt closes or transitions out).
    fn show_code(&mut self, grouped_code: &str);

    /// Clears any displayed verification code from the terminal so no stale
    /// display remains after conclusion, abort, or disconnect.
    fn clear_displayed_code(&mut self);

    /// Awaits either one line of user input (in a zeroizing buffer), EOF /
    /// terminal closure, or Ctrl+C interruption. When `read_lines` is `false`,
    /// Ctrl+C interruption and stdin EOF still resolve immediately while any
    /// premature typed lines are discarded and zeroized.
    fn next_input(
        &mut self,
        read_lines: bool,
    ) -> Pin<Box<dyn Future<Output = TerminalInput> + Send + '_>>;
}

/// Server backend abstraction for `shaman serve pair`.
pub(crate) trait PairBackend: Send + Sync {
    fn interactive_pairing_enabled(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + '_>>;

    fn list_relays(&self) -> Pin<Box<dyn Future<Output = Result<RelayListing>> + Send + '_>>;

    fn offer_invite(
        &self,
        request: OfferInviteRequest,
    ) -> Pin<Box<dyn Future<Output = Result<InviteOfferAnswer>> + Send + '_>>;

    fn open_desktop(
        &self,
        request: OpenInteractiveDesktopRequest,
    ) -> Pin<Box<dyn Future<Output = Result<PairDesktopStream>> + Send + '_>>;

    fn submit_desktop_code(
        &self,
        request: SubmitInteractiveCodeRequest,
    ) -> Pin<Box<dyn Future<Output = Result<InteractiveDesktopSubmitAnswer>> + Send + '_>>;

    fn cancel_desktop(
        &self,
        request: CancelInteractiveRequest,
    ) -> Pin<Box<dyn Future<Output = Result<InteractiveDesktopCancelAnswer>> + Send + '_>>;
}

type DesktopStateFuture =
    Pin<Box<dyn Future<Output = Option<Result<InteractiveDesktopState>>> + Send>>;
type NextDesktopStateFn = Box<dyn FnMut() -> DesktopStateFuture + Send>;

/// Live stream of Desktop (`D`) interactive pairing updates. Dropping this
/// stream signals UI closure to the Server.
pub(crate) struct PairDesktopStream {
    inner: NextDesktopStateFn,
    _guard: Box<dyn Send>,
}

impl PairDesktopStream {
    pub(crate) fn from_managed(stream: InteractiveDesktopStream) -> Self {
        let shared = std::sync::Arc::new(tokio::sync::Mutex::new(stream));
        let guard = shared.clone();
        Self {
            inner: Box::new(move || {
                let shared = shared.clone();
                Box::pin(async move { shared.lock().await.next().await })
            }),
            _guard: Box::new(guard),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_channel(
        rx: tokio::sync::mpsc::UnboundedReceiver<Result<InteractiveDesktopState>>,
        drop_guard: Box<dyn Send>,
    ) -> Self {
        let shared = std::sync::Arc::new(tokio::sync::Mutex::new(rx));
        Self {
            inner: Box::new(move || {
                let shared = shared.clone();
                Box::pin(async move { shared.lock().await.recv().await })
            }),
            _guard: drop_guard,
        }
    }

    pub(crate) async fn next(&mut self) -> Option<Result<InteractiveDesktopState>> {
        (self.inner)().await
    }
}

/// Production backend backed by [`ManagedClient`].
struct ManagedPairBackend {
    client: ManagedClient,
}

impl PairBackend for ManagedPairBackend {
    fn interactive_pairing_enabled(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + '_>> {
        Box::pin(async move {
            let status = self.client.interactive_pairing_status().await?;
            Ok(status.enabled)
        })
    }

    fn list_relays(&self) -> Pin<Box<dyn Future<Output = Result<RelayListing>> + Send + '_>> {
        Box::pin(async move { self.client.list_relays().await })
    }

    fn offer_invite(
        &self,
        request: OfferInviteRequest,
    ) -> Pin<Box<dyn Future<Output = Result<InviteOfferAnswer>> + Send + '_>> {
        Box::pin(async move { self.client.offer_invite(request).await })
    }

    fn open_desktop(
        &self,
        request: OpenInteractiveDesktopRequest,
    ) -> Pin<Box<dyn Future<Output = Result<PairDesktopStream>> + Send + '_>> {
        Box::pin(async move {
            let stream = self.client.open_interactive_desktop(request).await?;
            Ok(PairDesktopStream::from_managed(stream))
        })
    }

    fn submit_desktop_code(
        &self,
        request: SubmitInteractiveCodeRequest,
    ) -> Pin<Box<dyn Future<Output = Result<InteractiveDesktopSubmitAnswer>> + Send + '_>> {
        Box::pin(async move { self.client.submit_interactive_desktop_code(request).await })
    }

    fn cancel_desktop(
        &self,
        request: CancelInteractiveRequest,
    ) -> Pin<Box<dyn Future<Output = Result<InteractiveDesktopCancelAnswer>> + Send + '_>> {
        Box::pin(async move { self.client.cancel_interactive_desktop(request).await })
    }
}

/// Computes how many terminal rows writing `line` (followed by a newline)
/// advances the cursor on a terminal of width `terminal_width`.
fn terminal_rows_for_line(line: &str, terminal_width: Option<u16>) -> u16 {
    let width = terminal_width.filter(|&w| w > 0).map(usize::from);
    let mut total: u16 = 0;
    for segment in line.split('\n') {
        let rows = match width {
            Some(w) => segment.chars().count().max(1).div_ceil(w),
            None => 1,
        };
        total = total.saturating_add(u16::try_from(rows).unwrap_or(u16::MAX));
    }
    total.max(1)
}

fn current_terminal_width() -> Option<u16> {
    crossterm::terminal::size().ok().map(|(cols, _)| cols)
}

/// Erases the displayed verification code line and every subsequent prompt,
/// user-echoed input, and retry line below it using `crossterm` so erasure
/// works across macOS, Linux, and Windows terminals.
fn erase_displayed_code_from<W: Write>(out: &mut W, rows_since_code: u16) {
    let _ = if rows_since_code > 0 {
        crossterm::execute!(
            out,
            crossterm::cursor::MoveToColumn(0),
            crossterm::cursor::MoveUp(rows_since_code),
            crossterm::terminal::Clear(crossterm::terminal::ClearType::FromCursorDown),
        )
    } else {
        crossterm::execute!(
            out,
            crossterm::cursor::MoveToColumn(0),
            crossterm::terminal::Clear(crossterm::terminal::ClearType::FromCursorDown),
        )
    };
    let _ = out.flush();
}

/// Production interactive terminal using stdin/stderr TTY detection (works both
/// locally and over authenticated SSH PTYs).
struct StdPairTerminal {
    interactive: bool,
    line_rx: Option<tokio::sync::mpsc::Receiver<Option<Zeroizing<String>>>>,
    code_shown: bool,
    rows_since_code: u16,
}

impl StdPairTerminal {
    fn now() -> Self {
        let interactive = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
        Self {
            interactive,
            line_rx: None,
            code_shown: false,
            rows_since_code: 0,
        }
    }

    fn ensure_reader(&mut self) {
        if self.line_rx.is_some() {
            return;
        }
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        std::thread::Builder::new()
            .name("shaman-serve-pair-stdin".to_owned())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut locked = stdin.lock();
                loop {
                    let mut buf = Zeroizing::new(String::new());
                    match locked.read_line(&mut buf) {
                        Ok(0) | Err(_) => {
                            let _ = tx.blocking_send(None);
                            break;
                        }
                        Ok(_) => {
                            if tx.blocking_send(Some(buf)).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .ok();
        self.line_rx = Some(rx);
    }
}

impl PairTerminal for StdPairTerminal {
    fn is_interactive(&self) -> bool {
        self.interactive
    }

    fn write_line(&mut self, line: &str) {
        if self.code_shown {
            self.rows_since_code = self
                .rows_since_code
                .saturating_add(terminal_rows_for_line(line, current_terminal_width()));
        }
        let mut err = std::io::stderr();
        say(&mut err, line);
    }

    fn show_code(&mut self, grouped_code: &str) {
        let line = format!("Code to type on the other machine: {grouped_code}");
        self.code_shown = true;
        self.rows_since_code = terminal_rows_for_line(&line, current_terminal_width());
        let mut err = std::io::stderr();
        say(&mut err, &line);
    }

    fn clear_displayed_code(&mut self) {
        if !self.code_shown {
            return;
        }
        let rows = self.rows_since_code;
        self.code_shown = false;
        self.rows_since_code = 0;
        let mut err = std::io::stderr();
        erase_displayed_code_from(&mut err, rows);
    }

    fn next_input(
        &mut self,
        read_lines: bool,
    ) -> Pin<Box<dyn Future<Output = TerminalInput> + Send + '_>> {
        self.ensure_reader();
        Box::pin(async move {
            let Some(rx) = self.line_rx.as_mut() else {
                let _ = tokio::signal::ctrl_c().await;
                return TerminalInput::Interrupted;
            };
            loop {
                tokio::select! {
                    biased;
                    _ = tokio::signal::ctrl_c() => return TerminalInput::Interrupted,
                    maybe = rx.recv() => match maybe {
                        None | Some(None) => return TerminalInput::Eof,
                        Some(Some(line)) => {
                            if self.code_shown {
                                let trimmed = line.trim_end_matches(['\r', '\n']);
                                self.rows_since_code = self.rows_since_code.saturating_add(
                                    terminal_rows_for_line(trimmed, current_terminal_width()),
                                );
                            }
                            if read_lines {
                                return TerminalInput::Line(line);
                            }
                        }
                    }
                }
            }
        })
    }
}

/// Entry point for `shaman serve pair`.
pub async fn pair(mut config: ManagedClientConfig, arguments: PairArguments) -> u8 {
    let mut terminal = StdPairTerminal::now();
    if !terminal.is_interactive() {
        terminal.write_line(
            "Error: `shaman serve pair` requires an interactive terminal (over SSH, allocate a \
             terminal such as `ssh -t`). Use `shaman serve invite` for scripts.",
        );
        return FAILED;
    }

    let store_env = std::env::var(IDENTITY_STORE_ENV).ok();
    if let Some(strategy) = arguments.identity {
        let mut err = std::io::stderr();
        if let Err(code) = enforce_identity_strategy_arg(
            config.runtime().data_dir(),
            Some(strategy),
            store_env.as_deref(),
            crate::runtime::this_build_ships(),
            &mut err,
        ) {
            return code;
        }
        config = config.with_identity_strategy(strategy.into());
    }

    let mut err = std::io::stderr();
    let Some(client) = reach_server(config, &mut err).await else {
        return FAILED;
    };
    if let Some(strategy) = arguments.identity
        && let Err(code) = ensure_cli_identity_strategy(
            &client.administration(),
            strategy,
            store_env.as_deref(),
            &mut err,
        )
        .await
    {
        return code;
    }
    let backend = ManagedPairBackend { client };
    run_interactive_pair(&backend, &mut terminal, &arguments, Uuid::new_v4()).await
}

/// Formats a remaining duration in `MM:SS` countdown form (rounded up to whole
/// seconds while positive so `00:00` appears only at expiry).
pub fn format_countdown(remaining: Duration) -> String {
    let total_secs = if remaining.is_zero() {
        0
    } else {
        remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
    };
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Drives the complete interactive `shaman serve pair` session on `D`.
pub(crate) async fn run_interactive_pair(
    backend: &dyn PairBackend,
    terminal: &mut dyn PairTerminal,
    arguments: &PairArguments,
    owner_id: Uuid,
) -> u8 {
    if !terminal.is_interactive() {
        terminal.write_line(
            "Error: `shaman serve pair` requires an interactive terminal (over SSH, allocate a \
             terminal such as `ssh -t`). Use `shaman serve invite` for scripts.",
        );
        return FAILED;
    }

    match backend.interactive_pairing_enabled().await {
        Ok(true) => {}
        Ok(false) => {
            terminal.write_line(
                "Error: interactive pairing is turned off in Experimental settings on this \
                 server. Turn `interactive_pairing` on in settings to use `shaman serve pair`, \
                 or use `shaman serve invite` for a full invite.",
            );
            return FAILED;
        }
        Err(error) => {
            terminal.write_line(&format!("Error: {error}"));
            return FAILED;
        }
    }

    let offer_request = arguments.offer_request();

    // Check relay preconditions BEFORE calling `offer_invite` (ADR-0068) so
    // `shaman serve pair` never turns serving on or supersedes an existing
    // invite only to refuse because no canonical relay can be offered.
    let relays = match backend.list_relays().await {
        Ok(listing) => listing.relays,
        Err(error) => {
            terminal.write_line(&format!("Error: {error}"));
            return FAILED;
        }
    };
    if let Err(code) = check_relays_before_offer(&offer_request.relays, &relays, terminal) {
        return code;
    }

    let offered = match backend.offer_invite(offer_request.clone()).await {
        Ok(InviteOfferAnswer::Issued(offered)) => offered,
        Ok(refused) => {
            let mut buf = Vec::new();
            let code = invite_refused(&refused, &mut buf);
            for line in String::from_utf8_lossy(&buf).lines() {
                terminal.write_line(line);
            }
            return code;
        }
        Err(error) => {
            terminal.write_line(&format!("Error: {error}"));
            return FAILED;
        }
    };

    if let Some(serving) = offered.serving {
        terminal.write_line(serving_change_said(serving));
    }
    for way in &offered.left_out {
        terminal.write_line(&way_left_out_said(way));
    }

    let offered_relays: Vec<String> = offered
        .issued
        .ways
        .iter()
        .filter_map(|way| match way {
            Way::Relay(address) => Some(address.clone()),
            _ => None,
        })
        .collect();
    if offered_relays.is_empty() {
        terminal.write_line(
            "Error: interactive pairing requires at least one canonical offered relay. Log in \
             and serve through a relay first, or use `shaman serve invite` for a direct invite.",
        );
        return BAD_COMMAND_LINE;
    }

    let mut stream = match backend
        .open_desktop(OpenInteractiveDesktopRequest {
            owner_id,
            invite: InviteText(offered.issued.invite.0.clone()),
            offered_relays: offered_relays.clone(),
        })
        .await
    {
        Ok(stream) => stream,
        Err(error) => {
            terminal.write_line(&format!("Error: {error}"));
            return FAILED;
        }
    };

    terminal.write_line(&format!(
        "Role: {}",
        InteractivePairingRole::DesktopServer.label()
    ));
    terminal.write_line(DESKTOP_DIRECT_TRANSFER_INSTRUCTION);

    let mut awaiting_code_input = false;
    let mut deadline: Option<Instant> = None;

    let outcome_code = loop {
        let next_event = stream.next();
        let next_input = terminal.next_input(awaiting_code_input);
        tokio::select! {
            biased;
            maybe_event = next_event => match maybe_event {
                Some(Ok(state)) => {
                    if let Some(exit) = handle_desktop_state(
                        backend,
                        terminal,
                        &offer_request,
                        state,
                        &mut awaiting_code_input,
                        &mut deadline,
                    ).await {
                        break exit;
                    }
                }
                Some(Err(error)) => {
                    terminal.clear_displayed_code();
                    terminal.write_line(&format!("Interactive pairing ended: {error}"));
                    break FAILED;
                }
                None => {
                    terminal.clear_displayed_code();
                    terminal.write_line("Interactive pairing ended because the server closed the session.");
                    break FAILED;
                }
            },
            input = next_input => match input {
                TerminalInput::Interrupted => {
                    terminal.clear_displayed_code();
                    return handle_interrupt_cancel(backend, terminal, &offer_request, owner_id, stream).await;
                }
                TerminalInput::Eof => {
                    // Terminal / SSH session closed (EOF): drop stream so
                    // Server immediately tears down the attempt as UiClosed.
                    terminal.clear_displayed_code();
                    drop(stream);
                    return FAILED;
                }
                TerminalInput::Line(raw_line) => {
                    // Validate malformed input locally BEFORE touching the Server
                    // or extending any countdown, without echoing user input!
                    match InteractiveCode::parse(raw_line.trim()) {
                        Err(problem) => {
                            let countdown = deadline
                                .map(|d| format_countdown(d.saturating_duration_since(Instant::now())))
                                .unwrap_or_else(|| "00:00".to_owned());
                            terminal.write_line(&format!(
                                "{problem} (time remaining: {countdown}). Try again:"
                            ));
                        }
                        Ok(code) => {
                            let answer = backend
                                .submit_desktop_code(SubmitInteractiveCodeRequest { owner_id, code })
                                .await;
                            terminal.clear_displayed_code();
                            match answer {
                                Ok(InteractiveDesktopSubmitAnswer::Ok {
                                    outcome: InteractiveDesktopSubmitOutcome::Delivered,
                                }) => {
                                    terminal.write_line(InteractiveDesktopCloseReason::Delivered.summary());
                                    break SUCCESS;
                                }
                                Ok(InteractiveDesktopSubmitAnswer::Ok {
                                    outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
                                }) => {
                                    handle_uncertain_delivery(backend, terminal, &offer_request).await;
                                    break FAILED;
                                }
                                Ok(InteractiveDesktopSubmitAnswer::Err {
                                    error: InteractiveCodeSubmitError::WrongCode,
                                }) => {
                                    terminal.write_line(InteractiveDesktopCloseReason::WrongCode.summary());
                                    break FAILED;
                                }
                                Ok(InteractiveDesktopSubmitAnswer::Err { error }) => {
                                    terminal.write_line(&error.to_string());
                                    break FAILED;
                                }
                                Err(error) => {
                                    terminal.write_line(&format!("Error: {error}"));
                                    break FAILED;
                                }
                            }
                        }
                    }
                }
            },
        }
    };

    terminal.clear_displayed_code();
    drop(stream);
    outcome_code
}

async fn handle_desktop_state(
    backend: &dyn PairBackend,
    terminal: &mut dyn PairTerminal,
    offer_request: &OfferInviteRequest,
    state: InteractiveDesktopState,
    awaiting_code_input: &mut bool,
    deadline: &mut Option<Instant>,
) -> Option<u8> {
    match state {
        InteractiveDesktopState::AwaitingPeer {
            offered_relays,
            remaining_ms,
            ..
        } => {
            *awaiting_code_input = false;
            let remaining = Duration::from_millis(remaining_ms);
            *deadline = Some(Instant::now() + remaining);
            terminal.write_line(&format!(
                "Step: waiting for the other machine on {} (time remaining: {}). Press Ctrl+C to \
                 cancel.",
                offered_relays.join(", "),
                format_countdown(remaining),
            ));
            None
        }
        InteractiveDesktopState::Handshaking {
            selected_relay,
            remaining_ms,
            ..
        } => {
            *awaiting_code_input = false;
            let remaining = Duration::from_millis(remaining_ms);
            *deadline = Some(Instant::now() + remaining);
            terminal.write_line(&format!(
                "Step: verifying connection on relay {selected_relay} (time remaining: {})…",
                format_countdown(remaining),
            ));
            None
        }
        InteractiveDesktopState::ShowingFirstCode {
            selected_relay,
            d_to_l_code,
            remaining_ms,
            ..
        } => {
            let remaining = Duration::from_millis(remaining_ms);
            *deadline = Some(Instant::now() + remaining);
            *awaiting_code_input = true;
            terminal.write_line(&format!(
                "Relay: {selected_relay} · Time remaining: {}",
                format_countdown(remaining),
            ));
            terminal
                .write_line("Step 1 of 2: enter this code on the other machine's Shaman screen.");
            terminal.show_code(d_to_l_code.as_str());
            terminal.write_line(
                "Step 2 of 2: type the eight-character code shown on the other machine's screen \
                 (or press Ctrl+C to cancel):",
            );
            None
        }
        InteractiveDesktopState::Closed { reason } => {
            *awaiting_code_input = false;
            terminal.clear_displayed_code();
            if reason == InteractiveDesktopCloseReason::UncertainDelivery {
                handle_uncertain_delivery(backend, terminal, offer_request).await;
                Some(FAILED)
            } else {
                terminal.write_line(reason.summary());
                Some(if reason == InteractiveDesktopCloseReason::Delivered {
                    SUCCESS
                } else {
                    FAILED
                })
            }
        }
    }
}

async fn handle_interrupt_cancel(
    backend: &dyn PairBackend,
    terminal: &mut dyn PairTerminal,
    offer_request: &OfferInviteRequest,
    owner_id: Uuid,
    stream: PairDesktopStream,
) -> u8 {
    let answer = backend
        .cancel_desktop(CancelInteractiveRequest { owner_id })
        .await;
    drop(stream);
    match answer {
        Ok(InteractiveDesktopCancelAnswer::Ok {
            outcome: InteractiveDesktopCancelOutcome::UncertainDelivery,
        }) => {
            handle_uncertain_delivery(backend, terminal, offer_request).await;
            FAILED
        }
        Ok(InteractiveDesktopCancelAnswer::Ok {
            outcome: InteractiveDesktopCancelOutcome::CancelledBeforeRelease,
        }) => {
            terminal.write_line(InteractiveDesktopCloseReason::Cancelled.summary());
            INTERRUPTED
        }
        Ok(InteractiveDesktopCancelAnswer::Ok {
            outcome: InteractiveDesktopCancelOutcome::AlreadyClosed { reason },
        }) => {
            if reason == InteractiveDesktopCloseReason::UncertainDelivery {
                handle_uncertain_delivery(backend, terminal, offer_request).await;
                FAILED
            } else {
                terminal.write_line(reason.summary());
                if reason == InteractiveDesktopCloseReason::Delivered {
                    SUCCESS
                } else {
                    INTERRUPTED
                }
            }
        }
        Ok(InteractiveDesktopCancelAnswer::Err { error }) => {
            terminal.write_line(&error.to_string());
            INTERRUPTED
        }
        Err(_) => {
            terminal.write_line(InteractiveDesktopCloseReason::Cancelled.summary());
            INTERRUPTED
        }
    }
}

async fn handle_uncertain_delivery(
    backend: &dyn PairBackend,
    terminal: &mut dyn PairTerminal,
    offer_request: &OfferInviteRequest,
) {
    terminal.write_line(InteractiveDesktopCloseReason::UncertainDelivery.summary());
    terminal.write_line(
        "Replace the invite now so the uncertain invite can no longer be redeemed? [Y/n]:",
    );
    let replace = match terminal.next_input(true).await {
        TerminalInput::Line(answer) => {
            let trimmed = answer.trim();
            trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("y")
                || trimmed.eq_ignore_ascii_case("yes")
        }
        TerminalInput::Eof | TerminalInput::Interrupted => false,
    };
    if !replace {
        terminal.write_line(
            "Kept the original invite. It remains valid until spent, replaced, withdrawn, or \
             expired.",
        );
        return;
    }
    match backend.offer_invite(offer_request.clone()).await {
        Ok(InviteOfferAnswer::Issued(_)) => {
            terminal.write_line(
                "Replacement invite issued; the uncertain invite has been superseded and can no \
                 longer be used.",
            );
        }
        Ok(refused) => {
            let mut buf = Vec::new();
            let _ = invite_refused(&refused, &mut buf);
            for line in String::from_utf8_lossy(&buf).lines() {
                terminal.write_line(line);
            }
        }
        Err(error) => {
            terminal.write_line(&format!("Error: could not replace the invite: {error}"));
        }
    }
}

/// Validates that at least one canonical relay can be offered BEFORE calling
/// `offer_invite` (ADR-0068), so `shaman serve pair` never turns serving on or
/// supersedes an existing invite only to refuse because no relay is available.
fn check_relays_before_offer(
    asked: &InviteRelays,
    held: &[Relay],
    terminal: &mut dyn PairTerminal,
) -> std::result::Result<(), u8> {
    let way_withheld = |relay: &Relay, withheld: RelayWithheld| match withheld {
        RelayWithheld::AddressUnusable => WayLeftOut::RelayAddressUnusable {
            address: relay.address.clone(),
        },
        RelayWithheld::LoginNeeded => WayLeftOut::RelayLoginNeeded {
            relay: Box::new(relay.clone()),
        },
        RelayWithheld::NotServedThrough => WayLeftOut::RelayNotServedThrough {
            address: relay.address.clone(),
        },
    };

    match asked {
        InviteRelays::None => {
            terminal.write_line(
                "Error: interactive pairing requires at least one canonical offered relay. Log in \
                 and serve through a relay first, or use `shaman serve invite` for a direct invite.",
            );
            Err(BAD_COMMAND_LINE)
        }
        InviteRelays::Every => {
            if held.iter().any(|relay| RelayWithheld::of(relay).is_none()) {
                Ok(())
            } else {
                terminal.write_line(
                    "Error: interactive pairing requires at least one canonical offered relay. \
                     Log in and serve through a relay first, or use `shaman serve invite` for a \
                     direct invite.",
                );
                Err(BAD_COMMAND_LINE)
            }
        }
        InviteRelays::Only(addresses) => {
            if addresses.is_empty() {
                terminal.write_line(
                    "Error: interactive pairing requires at least one canonical offered relay. \
                     Log in and serve through a relay first, or use `shaman serve invite` for a \
                     direct invite.",
                );
                return Err(BAD_COMMAND_LINE);
            }
            let mut refusals = Vec::new();
            for asked_address in addresses {
                let address = match relay_address(asked_address) {
                    Ok(address) => address,
                    Err(failure) => {
                        terminal.write_line(&format!("Error: {}", failure.message));
                        return Err(BAD_COMMAND_LINE);
                    }
                };
                match held.iter().find(|relay| relay.address == address) {
                    None => refusals.push(WayLeftOut::NoRelayAt {
                        address,
                        held: held.iter().map(|relay| relay.address.clone()).collect(),
                    }),
                    Some(relay) => {
                        if let Some(withheld) = RelayWithheld::of(relay) {
                            refusals.push(way_withheld(relay, withheld));
                        }
                    }
                }
            }
            if !refusals.is_empty() {
                let refused = InviteOfferAnswer::RelayWithheld { why: refusals };
                let mut buf = Vec::new();
                let code = invite_refused(&refused, &mut buf);
                for line in String::from_utf8_lossy(&buf).lines() {
                    terminal.write_line(line);
                }
                return Err(code);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use tokio::sync::{Notify, mpsc};

    use super::*;
    use crate::protocol::{
        IssuedInvite, PeerGrantPreset, RelayState, interactive_pairing::RedactedInteractiveCode,
    };

    struct ScriptedTerminal {
        interactive: bool,
        lines_out: Vec<String>,
        shown_codes: Vec<String>,
        cleared_count: usize,
        inputs: mpsc::UnboundedReceiver<Option<Zeroizing<String>>>,
        interrupt: Arc<Notify>,
    }

    impl ScriptedTerminal {
        fn new(
            interactive: bool,
        ) -> (
            Self,
            mpsc::UnboundedSender<Option<Zeroizing<String>>>,
            Arc<Notify>,
        ) {
            let (tx, rx) = mpsc::unbounded_channel();
            let interrupt = Arc::new(Notify::new());
            (
                Self {
                    interactive,
                    lines_out: Vec::new(),
                    shown_codes: Vec::new(),
                    cleared_count: 0,
                    inputs: rx,
                    interrupt: interrupt.clone(),
                },
                tx,
                interrupt,
            )
        }
    }

    impl PairTerminal for ScriptedTerminal {
        fn is_interactive(&self) -> bool {
            self.interactive
        }

        fn write_line(&mut self, line: &str) {
            self.lines_out.push(line.to_owned());
        }

        fn show_code(&mut self, grouped_code: &str) {
            self.shown_codes.push(grouped_code.to_owned());
        }

        fn clear_displayed_code(&mut self) {
            self.cleared_count += 1;
        }

        fn next_input(
            &mut self,
            read_lines: bool,
        ) -> Pin<Box<dyn Future<Output = TerminalInput> + Send + '_>> {
            let notify = self.interrupt.clone();
            Box::pin(async move {
                loop {
                    tokio::select! {
                        biased;
                        () = notify.notified() => return TerminalInput::Interrupted,
                        maybe = self.inputs.recv() => match maybe {
                            None | Some(None) => return TerminalInput::Eof,
                            Some(Some(line)) => {
                                if read_lines {
                                    return TerminalInput::Line(line);
                                }
                            }
                        }
                    }
                }
            })
        }
    }

    fn served_relay(address: &str) -> Relay {
        Relay {
            address: address.to_owned(),
            state: RelayState::LoggedIn,
            unreachable: None,
            account: None,
            login: None,
            serve_through: true,
            login_needed_notice: None,
            pinned_in: None,
        }
    }

    struct FakePairBackend {
        enabled: AtomicBool,
        relays: Mutex<Vec<Relay>>,
        offer_calls: AtomicUsize,
        open_calls: AtomicUsize,
        submitted_codes: Mutex<Vec<String>>,
        submit_answer: Mutex<Option<InteractiveDesktopSubmitAnswer>>,
        cancel_answer: Mutex<InteractiveDesktopCancelAnswer>,
        stream_rx: Mutex<Option<mpsc::UnboundedReceiver<Result<InteractiveDesktopState>>>>,
        stream_dropped: Arc<AtomicBool>,
        relay_offered: bool,
    }

    impl FakePairBackend {
        fn new(
            enabled: bool,
        ) -> (
            Self,
            mpsc::UnboundedSender<Result<InteractiveDesktopState>>,
            Arc<AtomicBool>,
        ) {
            let (tx, rx) = mpsc::unbounded_channel();
            let dropped = Arc::new(AtomicBool::new(false));
            (
                Self {
                    enabled: AtomicBool::new(enabled),
                    relays: Mutex::new(vec![served_relay("https://relay.example.com")]),
                    offer_calls: AtomicUsize::new(0),
                    open_calls: AtomicUsize::new(0),
                    submitted_codes: Mutex::new(Vec::new()),
                    submit_answer: Mutex::new(Some(InteractiveDesktopSubmitAnswer::Ok {
                        outcome: InteractiveDesktopSubmitOutcome::Delivered,
                    })),
                    cancel_answer: Mutex::new(InteractiveDesktopCancelAnswer::Ok {
                        outcome: InteractiveDesktopCancelOutcome::CancelledBeforeRelease,
                    }),
                    stream_rx: Mutex::new(Some(rx)),
                    stream_dropped: dropped.clone(),
                    relay_offered: true,
                },
                tx,
                dropped,
            )
        }
    }

    struct FlagDrop(Arc<AtomicBool>);
    impl Drop for FlagDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    impl PairBackend for FakePairBackend {
        fn interactive_pairing_enabled(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + '_>> {
            let enabled = self.enabled.load(Ordering::Acquire);
            Box::pin(async move { Ok(enabled) })
        }

        fn list_relays(&self) -> Pin<Box<dyn Future<Output = Result<RelayListing>> + Send + '_>> {
            let relays = self.relays.lock().unwrap().clone();
            Box::pin(async move {
                Ok(RelayListing {
                    instance: Uuid::nil(),
                    revision: 1,
                    relays,
                })
            })
        }

        fn offer_invite(
            &self,
            _request: OfferInviteRequest,
        ) -> Pin<Box<dyn Future<Output = Result<InviteOfferAnswer>> + Send + '_>> {
            self.offer_calls.fetch_add(1, Ordering::AcqRel);
            let relay_offered = self.relay_offered;
            Box::pin(async move {
                Ok(InviteOfferAnswer::Issued(Box::new(
                    crate::protocol::OfferedInvite {
                        issued: IssuedInvite {
                            direct: vec![],
                            expires_at: std::time::SystemTime::now()
                                + std::time::Duration::from_secs(600),
                            invite: InviteText("shaman-v2-SYNTHETICINVITE".to_owned()),
                            ways: if relay_offered {
                                vec![Way::Relay("https://relay.example.com".to_owned())]
                            } else {
                                vec![Way::Direct("192.168.1.20:7777".parse().unwrap())]
                            },
                            serial: 1,
                        },
                        grant: PeerGrantPreset::Operate.grant(),
                        expires_in_seconds: 600,
                        serving: None,
                        left_out: Vec::new(),
                        not_answering: Vec::new(),
                    },
                )))
            })
        }

        fn open_desktop(
            &self,
            _request: OpenInteractiveDesktopRequest,
        ) -> Pin<Box<dyn Future<Output = Result<PairDesktopStream>> + Send + '_>> {
            self.open_calls.fetch_add(1, Ordering::AcqRel);
            let rx = self.stream_rx.lock().unwrap().take().unwrap();
            let dropped = self.stream_dropped.clone();
            Box::pin(async move {
                Ok(PairDesktopStream::from_channel(
                    rx,
                    Box::new(FlagDrop(dropped)),
                ))
            })
        }

        fn submit_desktop_code(
            &self,
            request: SubmitInteractiveCodeRequest,
        ) -> Pin<Box<dyn Future<Output = Result<InteractiveDesktopSubmitAnswer>> + Send + '_>>
        {
            self.submitted_codes
                .lock()
                .unwrap()
                .push(request.code.canonical().to_owned());
            let answer = self.submit_answer.lock().unwrap().clone().unwrap();
            Box::pin(async move { Ok(answer) })
        }

        fn cancel_desktop(
            &self,
            _request: CancelInteractiveRequest,
        ) -> Pin<Box<dyn Future<Output = Result<InteractiveDesktopCancelAnswer>> + Send + '_>>
        {
            let answer = self.cancel_answer.lock().unwrap().clone();
            Box::pin(async move { Ok(answer) })
        }
    }

    fn default_args() -> PairArguments {
        PairArguments {
            no_addresses: false,
            relay: Vec::new(),
            wsl: false,
            grant: InviteGrantArguments::default(),
            identity: None,
        }
    }

    #[tokio::test]
    async fn non_interactive_terminal_refuses_without_opening_attempt() {
        let (backend, _tx, _dropped) = FakePairBackend::new(true);
        let (mut terminal, _in_tx, _int) = ScriptedTerminal::new(false);
        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, FAILED);
        assert_eq!(backend.offer_calls.load(Ordering::Acquire), 0);
        assert_eq!(backend.open_calls.load(Ordering::Acquire), 0);
        assert!(
            terminal
                .lines_out
                .iter()
                .any(|l| l.contains("interactive terminal") && l.contains("ssh -t")),
            "{:?}",
            terminal.lines_out
        );
    }

    #[tokio::test]
    async fn disabled_setting_refuses_without_opening_attempt() {
        let (backend, _tx, _dropped) = FakePairBackend::new(false);
        let (mut terminal, _in_tx, _int) = ScriptedTerminal::new(true);
        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, FAILED);
        assert_eq!(backend.offer_calls.load(Ordering::Acquire), 0);
        assert_eq!(backend.open_calls.load(Ordering::Acquire), 0);
        assert!(
            terminal
                .lines_out
                .iter()
                .any(|l| l.contains("Experimental settings")),
            "{:?}",
            terminal.lines_out
        );
    }

    #[tokio::test]
    async fn malformed_input_stays_local_then_matching_code_delivers_and_clears_display() {
        let (backend, tx, dropped) = FakePairBackend::new(true);
        let (mut terminal, in_tx, _int) = ScriptedTerminal::new(true);

        tx.send(Ok(InteractiveDesktopState::AwaitingPeer {
            role: InteractivePairingRole::DesktopServer,
            offered_relays: vec!["https://relay.example.com".to_owned()],
            remaining_ms: 120_000,
        }))
        .unwrap();
        tx.send(Ok(InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 90_000,
        }))
        .unwrap();

        // First send malformed look-alike, then malformed short, then valid L->D code.
        in_tx
            .send(Some(Zeroizing::new("07QF-2MXP\n".to_owned())))
            .unwrap();
        in_tx
            .send(Some(Zeroizing::new("ABCD\n".to_owned())))
            .unwrap();
        in_tx
            .send(Some(Zeroizing::new("wxyz-2345\n".to_owned())))
            .unwrap();

        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, SUCCESS);
        assert_eq!(terminal.shown_codes, vec!["K7QF-2MXP"]);
        assert!(
            terminal.cleared_count > 0,
            "display must be cleared on exit"
        );
        assert!(
            dropped.load(Ordering::Acquire),
            "stream must be dropped on exit"
        );
        // Only the ONE well-formed submission reached the server!
        assert_eq!(
            *backend.submitted_codes.lock().unwrap(),
            vec!["WXYZ2345".to_owned()]
        );
        // Malformed input never echoed!
        assert!(
            !terminal
                .lines_out
                .iter()
                .any(|l| l.contains("07QF") || l.contains("ABCD")),
            "malformed input must not be echoed: {:?}",
            terminal.lines_out
        );
        // Never prints the full invite string!
        assert!(
            !terminal
                .lines_out
                .iter()
                .any(|l| l.contains("SYNTHETICINVITE")),
            "invite text must not leak to CLI output"
        );
    }

    #[tokio::test]
    async fn uncertain_delivery_explains_and_offers_immediate_replacement() {
        let (backend, tx, _dropped) = FakePairBackend::new(true);
        *backend.submit_answer.lock().unwrap() = Some(InteractiveDesktopSubmitAnswer::Ok {
            outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
        });
        let (mut terminal, in_tx, _int) = ScriptedTerminal::new(true);

        tx.send(Ok(InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 60_000,
        }))
        .unwrap();
        in_tx
            .send(Some(Zeroizing::new("WXYZ-2345\n".to_owned())))
            .unwrap();
        // Confirm immediate replacement ("y").
        in_tx.send(Some(Zeroizing::new("y\n".to_owned()))).unwrap();

        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, FAILED);
        assert_eq!(
            backend.offer_calls.load(Ordering::Acquire),
            2,
            "initial invite + immediate replacement invite"
        );
        assert!(
            terminal.lines_out.iter().any(|l| l.contains("uncertain")),
            "{:?}",
            terminal.lines_out
        );
        assert!(
            terminal
                .lines_out
                .iter()
                .any(|l| l.contains("Replacement invite issued")),
            "{:?}",
            terminal.lines_out
        );
    }

    #[tokio::test]
    async fn terminal_eof_immediately_drops_stream_and_clears_display() {
        let (backend, tx, dropped) = FakePairBackend::new(true);
        let (mut terminal, in_tx, _int) = ScriptedTerminal::new(true);
        tx.send(Ok(InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 60_000,
        }))
        .unwrap();
        in_tx.send(None).unwrap();

        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, FAILED);
        assert!(
            dropped.load(Ordering::Acquire),
            "EOF must drop SSE stream immediately"
        );
        assert!(terminal.cleared_count > 0);
    }

    #[tokio::test]
    async fn interrupt_cancel_before_release_and_racing_release_offers_replacement() {
        // 1. Clean Ctrl+C cancel before release exits INTERRUPTED (130) and clears display.
        let (backend, tx, dropped) = FakePairBackend::new(true);
        let (mut terminal, _in_tx, interrupt) = ScriptedTerminal::new(true);
        tx.send(Ok(InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 60_000,
        }))
        .unwrap();
        interrupt.notify_one();
        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, INTERRUPTED);
        assert!(dropped.load(Ordering::Acquire));
        assert!(terminal.cleared_count > 0);
        assert!(
            terminal.lines_out.iter().any(|l| l.contains("cancelled")),
            "{:?}",
            terminal.lines_out
        );

        // 2. Ctrl+C racing release -> UncertainDelivery -> immediate replacement!
        let (backend2, tx2, _dropped2) = FakePairBackend::new(true);
        *backend2.cancel_answer.lock().unwrap() = InteractiveDesktopCancelAnswer::Ok {
            outcome: InteractiveDesktopCancelOutcome::UncertainDelivery,
        };
        let (mut terminal2, in_tx2, interrupt2) = ScriptedTerminal::new(true);
        tx2.send(Ok(InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 60_000,
        }))
        .unwrap();
        interrupt2.notify_one();
        in_tx2.send(Some(Zeroizing::new("y\n".to_owned()))).unwrap();

        let code2 =
            run_interactive_pair(&backend2, &mut terminal2, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code2, FAILED);
        assert_eq!(backend2.offer_calls.load(Ordering::Acquire), 2);
        assert!(
            terminal2
                .lines_out
                .iter()
                .any(|l| l.contains("Replacement invite issued")),
            "{:?}",
            terminal2.lines_out
        );
    }

    #[tokio::test]
    async fn toggle_off_during_session_closes_cleanly_and_clears_display() {
        let (backend, tx, _dropped) = FakePairBackend::new(true);
        let (mut terminal, _in_tx, _interrupt) = ScriptedTerminal::new(true);
        tx.send(Ok(InteractiveDesktopState::ShowingFirstCode {
            role: InteractivePairingRole::DesktopServer,
            selected_relay: "https://relay.example.com".to_owned(),
            d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
            remaining_ms: 60_000,
        }))
        .unwrap();
        tx.send(Ok(InteractiveDesktopState::Closed {
            reason: InteractiveDesktopCloseReason::FeatureDisabled,
        }))
        .unwrap();

        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, FAILED);
        assert!(terminal.cleared_count > 0);
        assert!(
            terminal
                .lines_out
                .iter()
                .any(|l| l.contains("turned off in Experimental settings")),
            "{:?}",
            terminal.lines_out
        );
    }

    #[tokio::test]
    async fn missing_or_withheld_relay_refuses_before_offering_invite() {
        // 1. No eligible relay held at all -> refuses BAD_COMMAND_LINE without calling offer_invite.
        let (backend, _tx, _dropped) = FakePairBackend::new(true);
        backend.relays.lock().unwrap().clear();
        let (mut terminal, _in_tx, _interrupt) = ScriptedTerminal::new(true);
        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, BAD_COMMAND_LINE);
        assert_eq!(
            backend.offer_calls.load(Ordering::Acquire),
            0,
            "must not turn serving on or supersede an existing invite before checking relays"
        );
        assert_eq!(backend.open_calls.load(Ordering::Acquire), 0);

        // 2. Named `--relay` is not served through -> refuses without calling offer_invite.
        let (backend2, _tx2, _dropped2) = FakePairBackend::new(true);
        let mut relay = served_relay("https://relay.example.com");
        relay.serve_through = false;
        *backend2.relays.lock().unwrap() = vec![relay];
        let mut args = default_args();
        args.relay = vec!["https://relay.example.com".to_owned()];
        let (mut terminal2, _in_tx2, _interrupt2) = ScriptedTerminal::new(true);
        let code2 = run_interactive_pair(&backend2, &mut terminal2, &args, Uuid::new_v4()).await;
        assert_eq!(code2, FAILED);
        assert_eq!(backend2.offer_calls.load(Ordering::Acquire), 0);
        assert_eq!(backend2.open_calls.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn terminal_eof_during_awaiting_peer_immediately_drops_stream() {
        let (backend, tx, dropped) = FakePairBackend::new(true);
        let (mut terminal, in_tx, _int) = ScriptedTerminal::new(true);
        tx.send(Ok(InteractiveDesktopState::AwaitingPeer {
            role: InteractivePairingRole::DesktopServer,
            offered_relays: vec!["https://relay.example.com".to_owned()],
            remaining_ms: 120_000,
        }))
        .unwrap();
        // Close stdin while still in AwaitingPeer (read_lines == false).
        in_tx.send(None).unwrap();

        let code =
            run_interactive_pair(&backend, &mut terminal, &default_args(), Uuid::new_v4()).await;
        assert_eq!(code, FAILED);
        assert!(
            dropped.load(Ordering::Acquire),
            "EOF during AwaitingPeer must drop SSE stream immediately"
        );
    }

    #[test]
    fn terminal_row_counting_and_crossterm_erasure_cover_wrapped_and_retry_lines() {
        // Code line (44 chars) on an 80-col terminal = 1 row.
        let code_rows =
            terminal_rows_for_line("Code to type on the other machine: K7QF-2MXP", Some(80));
        assert_eq!(code_rows, 1);

        // Long Step 2 prompt (107 chars) on an 80-col terminal wraps to 2 rows.
        let prompt_rows = terminal_rows_for_line(
            "Step 2 of 2: type the eight-character code shown on the other machine's screen \
             (or press Ctrl+C to cancel):",
            Some(80),
        );
        assert_eq!(prompt_rows, 2);

        // User malformed input + retry error + valid input = 3 more rows -> 6 total.
        let total = code_rows
            + prompt_rows
            + terminal_rows_for_line("07QF-2MXP", Some(80))
            + terminal_rows_for_line("bad char (time remaining: 01:28). Try again:", Some(80))
            + terminal_rows_for_line("WXYZ-2345", Some(80));
        assert_eq!(total, 6);

        let mut buf = Vec::new();
        erase_displayed_code_from(&mut buf, total);
        let written = String::from_utf8(buf).expect("crossterm ANSI output is UTF-8");
        assert!(
            written.contains("\x1b[6A") && written.contains("\x1b[J"),
            "expected crossterm MoveUp(6) + Clear(FromCursorDown): {written:?}"
        );
    }
}
