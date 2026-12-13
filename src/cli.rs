//! `shaman relay` and `shaman serve`: a thin Client over the routes `/relay` and
//! `/serve` use, for a machine with no one at its screen. Whatever would make
//! them differ from those surfaces is the Server's to decide: what an Invite
//! offers, what is turned on for it, and whether a login begins.
//!
//! What a command was asked for goes to standard output, and only that, so a
//! script can capture it. Everything else goes to standard error, and neither
//! carries colour but an Invite's QR code, drawn dark on light. An Invite and its
//! short code reach no Log (ADR-0008) and are never taken as arguments. How each
//! command exits is [`EXIT_STATUSES`], which `docs/relay/README.md` repeats.

mod interrupted;
mod pair;
mod peers;
mod update;
mod wsl;

use std::io::{IsTerminal as _, Write};

mod identity;
pub(crate) use identity::said_identity_refusal;
pub use identity::{
    IDENTITY_CONSENT_REQUIRED, IDENTITY_STORE_ENV, IdentityCommand, IdentityStrategyArg,
    SoftwareTier, enforce_identity_strategy_arg, enforce_identity_strategy_arg_for_this_build,
    identity, identity_line,
};

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use shaman_tui::InviteQrCode;

use crate::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        InviteOfferAnswer, InviteRelays, OfferInviteRequest, OfferedInvite, Relay, RelayLogin,
        RelayLoginOutcome, RelayLoginRefusal, RelayLoginStanding, RelayState, ServingChange,
        SessionError, SessionErrorCode, Way, WayLeftOut,
    },
    relay_said,
};

pub use pair::PairArguments;
pub use peers::{InviteGrantArguments, PeersArguments};
pub use update::{
    NOT_UPDATED, UPDATE_EXIT_STATUSES, UpdateArguments, update, update_exit_status_help,
};
pub use wsl::{
    UNSUPPORTED_PLATFORM_MESSAGE as WSL_UNSUPPORTED_PLATFORM_MESSAGE, WslCommand,
    WslSetupArguments, wsl, wsl_with_io,
};

pub const SUCCESS: u8 = 0;
pub const FAILED: u8 = 1;
pub const BAD_COMMAND_LINE: u8 = 2;
pub const REMOVAL_UNCONFIRMED: u8 = 3;
pub const LOGIN_REFUSED: u8 = 4;
pub const LOGIN_LAPSED: u8 = 5;
pub const INTERRUPTED: u8 = 130;

/// How the commands exit and what each status means: the one source for their
/// help and for `docs/relay/README.md`, which a test holds to these words.
pub const EXIT_STATUSES: [(u8, &str); 7] = [
    (SUCCESS, "It did as asked, or that already held"),
    (FAILED, "It could not, saying why on standard error"),
    (
        BAD_COMMAND_LINE,
        "Its command line cannot be read, an address no relay could be at among that",
    ),
    (
        REMOVAL_UNCONFIRMED,
        "`relay remove` removed the relay here, but the relay did not answer, so it may still \
         hold a login for this server until its operator removes it",
    ),
    (
        LOGIN_REFUSED,
        "`relay login` was refused: by you at the identity provider, or by the relay, whose \
         operator is the one to ask",
    ),
    (
        LOGIN_LAPSED,
        "`relay login` ended with no one refusing it: it expired or the relay stopped answering, \
         and trying again may help",
    ),
    (
        INTERRUPTED,
        "`relay login` was interrupted by Ctrl+C, which leaves the login under way",
    ),
];

/// What the exit statuses leave out, in their help and in the docs alike.
pub const EXIT_BY_SIGNAL: &str = "SIGTERM and SIGHUP end a command by the signal, with no status \
                                  of these, and leave a login under way at the server as well.";

/// How the commands exit, as their help says.
pub fn exit_status_help() -> String {
    let statuses = EXIT_STATUSES
        .iter()
        .map(|(status, meaning)| format!("  {status:<4} {meaning}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("Exit status:\n{statuses}\n\n{EXIT_BY_SIGNAL}")
}

/// What turns Serving on, for a reader at a command line.
const TURNS_SERVING_ON: &str = "`shaman serve invite`";

/// The Server's Relays, as `/relay` manages them.
#[derive(Debug, Subcommand)]
pub enum RelayCommand {
    /// Lists the Server's Relays and how each stands.
    List {
        /// Prints them as JSON, as `docs/relay/README.md` documents it.
        #[arg(long)]
        json: bool,
    },
    /// Adds a Relay by its address. Adding one held already is success.
    Add { address: String },
    /// Logs in at a Relay, following a login already under way, and stays until
    /// the login ends. Interrupting this leaves the login under way at the Server.
    Login {
        address: String,
        /// Requests an exact strategy (`hardware`, `hybrid` or `software`) when
        /// creating this server's identity for the first time.
        #[arg(long, value_enum)]
        identity: Option<IdentityStrategyArg>,
    },
    /// Chooses whether this machine is reachable through a Relay.
    ServeThrough {
        address: String,
        #[arg(value_enum)]
        choice: OnOff,
    },
    /// Removes a Relay, and forgets this Server's Login there. It does not ask.
    Remove { address: String },
}

/// Whether this machine is to Serve through a Relay.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

/// Serving, as `/serve` manages it.
#[derive(Debug, Subcommand)]
pub enum ServeCommand {
    /// Issues an Invite, printing it on standard output and everything else on
    /// standard error. It turns Serving on where it is off, and offers every way
    /// `/serve` would tick unless told otherwise. The Invite replaces any issued
    /// before it, so running this twice kills the first.
    #[command(after_help = exit_status_help())]
    Invite(InviteArguments),
    /// Guides an interactive terminal (locally or over authenticated SSH)
    /// through experimental two-code interactive pairing over a shared relay.
    #[command(after_help = exit_status_help())]
    Pair(PairArguments),
    /// Lists this server's peers, the servers and phones that may reach it,
    /// removes them, and changes what each may do here.
    #[command(after_help = exit_status_help())]
    Peers(PeersArguments),
}

#[derive(Args, Debug)]
pub struct InviteArguments {
    /// Offers none of this machine's own addresses, for an Invite reached only
    /// through a Relay.
    #[arg(long)]
    no_addresses: bool,
    /// Offers no Relay.
    #[arg(long)]
    no_relays: bool,
    /// Offers this Relay, and among Relays only those named; repeatable. It fails
    /// where the Server cannot offer one.
    #[arg(long, value_name = "ADDRESS")]
    relay: Vec<String>,
    /// Offers the host-only WSL way (Hyper-V / vsock) when WSL serving is enabled.
    #[arg(long)]
    wsl: bool,
    #[command(flatten)]
    grant: InviteGrantArguments,
    /// Prints the Invite, its ways, its short code and what it grants as JSON on
    /// standard output.
    #[arg(long)]
    json: bool,
    /// Draws the Invite as a QR code on standard error too, once, for a phone
    /// to scan: where standard error is a terminal large enough to show it
    /// whole, and otherwise says why not. Standard output stays as it is.
    #[arg(long)]
    qr: bool,
    /// Requests an exact strategy (`hardware`, `hybrid` or `software`) when
    /// creating this server's identity for the first time.
    #[arg(long, value_enum)]
    identity: Option<IdentityStrategyArg>,
}

impl InviteArguments {
    /// What the Server is asked for, or why nothing could come of asking, which
    /// says more than clap's own word on arguments that conflict would.
    fn request(&self) -> std::result::Result<OfferInviteRequest, &'static str> {
        if self.no_addresses && self.no_relays && !self.wsl {
            return Err("--no-addresses and --no-relays together leave an invite no way to offer");
        }
        if self.no_relays && !self.relay.is_empty() {
            return Err("--no-relays offers no relay, and --relay names one to offer");
        }
        Ok(OfferInviteRequest {
            addresses: !self.no_addresses,
            relays: if self.no_relays {
                InviteRelays::None
            } else if self.relay.is_empty() {
                InviteRelays::Every
            } else {
                InviteRelays::Only(self.relay.clone())
            },
            wsl: self.wsl.then_some(true),
            grant: self.grant.stated(),
        })
    }
}

/// Runs `command` against the Channel's Server, starting one as a Client would,
/// answering the status to exit with.
pub async fn relay(config: ManagedClientConfig, command: RelayCommand) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    if let RelayCommand::Login {
        identity: Some(strategy),
        ..
    } = &command
    {
        let store_env = std::env::var(IDENTITY_STORE_ENV).ok();
        if let Err(code) = enforce_identity_strategy_arg(
            config.runtime().data_dir(),
            Some(*strategy),
            store_env.as_deref(),
            crate::runtime::this_build_ships(),
            &mut err,
        ) {
            return code;
        }
    }
    let Some(client) = reach_server(config, &mut err).await else {
        return FAILED;
    };
    let finished = match command {
        RelayCommand::List { json } => list(&client, json, &mut out, &mut err).await,
        RelayCommand::Add { address } => add(&client, &address, &mut err).await,
        RelayCommand::Login {
            address,
            identity: _,
        } => log_in(&client, &address, &mut out, &mut err).await,
        RelayCommand::ServeThrough { address, choice } => {
            serve_through(&client, &address, choice, &mut err).await
        }
        RelayCommand::Remove { address } => remove(&client, &address, &mut err).await,
    };
    finished.unwrap_or_else(|error| failed(&error, &mut err))
}

/// Runs `command` against the Channel's Server, as [`relay`] does.
pub async fn serve(config: ManagedClientConfig, command: ServeCommand) -> u8 {
    match command {
        ServeCommand::Invite(arguments) => invite(config, arguments).await,
        ServeCommand::Pair(arguments) => pair::pair(config, arguments).await,
        ServeCommand::Peers(arguments) => peers::peers(config, arguments).await,
    }
}

async fn invite(config: ManagedClientConfig, arguments: InviteArguments) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    // Nothing needs a Server to tell this, so none is started for it.
    let request = match arguments.request() {
        Ok(request) => request,
        Err(why) => {
            say(&mut err, &format!("error: {why}"));
            return BAD_COMMAND_LINE;
        }
    };
    if let Some(strategy) = arguments.identity {
        let store_env = std::env::var(IDENTITY_STORE_ENV).ok();
        if let Err(code) = enforce_identity_strategy_arg(
            config.runtime().data_dir(),
            Some(strategy),
            store_env.as_deref(),
            crate::runtime::this_build_ships(),
            &mut err,
        ) {
            return code;
        }
    }
    let Some(client) = reach_server(config, &mut err).await else {
        return FAILED;
    };
    match client.offer_invite(request).await {
        Ok(InviteOfferAnswer::Issued(offered)) => print_invite(
            &offered,
            Printing {
                json: arguments.json,
                qr: arguments.qr,
            },
            StandardError::now(),
            &mut out,
            &mut err,
        ),
        Ok(refused) => invite_refused(&refused, &mut err),
        Err(error) => failed(&error, &mut err),
    }
}

/// What is said of what asking for an Invite did to Serving.
fn serving_change_said(change: ServingChange) -> &'static str {
    match change {
        ServingChange::TurnedOn => {
            "Serving is now on: this machine can be reached by the servers paired with it"
        }
        ServingChange::Recovered => "The serving listener, which had failed, is listening again",
        ServingChange::CouldNotStart => {
            "Serving is asked for now (serving.enabled), and could not start"
        }
    }
}

/// Why a way is not offered, and what to run to put it right: what `/relay` and
/// `/serve` say of it, with this command line's commands for their keys.
fn way_left_out_said(way: &WayLeftOut) -> String {
    match way {
        WayLeftOut::NoRelayAt { address, held } => {
            let holds = if held.is_empty() {
                "it holds none".to_owned()
            } else {
                format!("it holds {}", held.join(", "))
            };
            format!(
                "This server holds no relay at {address}: {holds}. `shaman relay add {address}` \
                 adds it"
            )
        }
        WayLeftOut::NoRelayHeld => {
            "This server holds no relay; `shaman relay add <address>` adds one".to_owned()
        }
        WayLeftOut::RelayAddressUnusable { address } => format!(
            "The relay at {address} cannot be offered: {why}. `shaman relay remove {address}` \
             removes it",
            why = crate::pairing::relay::undiallable(address)
        ),
        WayLeftOut::RelayLoginNeeded { relay } if pending(relay) => format!(
            "The relay at {address} needs a login, and one is under way: `shaman relay login \
             {address}` shows it",
            address = relay.address
        ),
        WayLeftOut::RelayLoginNeeded { relay } => format!(
            "The relay at {address} cannot be offered: {standing}. `shaman relay login {address}` \
             logs in there",
            address = relay.address,
            standing = relay_said::relay_standing(relay)
        ),
        WayLeftOut::RelayNotServedThrough { address } => format!(
            "This server does not serve through the relay at {address}, so an invite cannot \
             offer it. `shaman relay serve-through {address} on` makes this machine reachable \
             through it"
        ),
        WayLeftOut::ListenerOff => "The serving listener is off (serving.listener), so this \
                                    offers none of this machine's addresses"
            .to_owned(),
        WayLeftOut::ListenerNotListening { reason } => format!(
            "The serving listener is not listening, so this offers none of this machine's \
             addresses: {reason}"
        ),
        WayLeftOut::ListenerLoopback { at } => format!(
            "The serving listener listens at {at}, which only this machine can reach \
             (serving.bindAddress), so this offers none of its addresses"
        ),
        WayLeftOut::NoAddress => {
            "This machine has no address another machine could reach it at, so this offers none"
                .to_owned()
        }
        WayLeftOut::AddressesUnknown { reason } => {
            format!("This machine's addresses could not be found: {reason}")
        }
        WayLeftOut::WslOff => "WSL serving is off, so this offers no WSL way".to_owned(),
        WayLeftOut::WslNotListening { reason } => {
            format!(
                "The WSL serving listener is not listening, so this offers no WSL way: {reason}"
            )
        }
    }
}

/// Says why no Invite was issued, and what asking for one did to Serving.
fn invite_refused(refused: &InviteOfferAnswer, err: &mut dyn Write) -> u8 {
    let serving = match refused {
        InviteOfferAnswer::Issued(_) => return SUCCESS,
        InviteOfferAnswer::RelayWithheld { why } => {
            for way in why {
                say(err, &format!("Error: {}", way_left_out_said(way)));
            }
            None
        }
        InviteOfferAnswer::NothingToOffer { serving, why } => {
            say(err, "Error: An invite has no way to offer");
            for way in why {
                say(err, &way_left_out_said(way));
            }
            *serving
        }
        InviteOfferAnswer::Failed {
            serving,
            message,
            identity_problem,
        } => {
            match identity_problem {
                Some(problem) => identity::say_identity_problem(problem, err),
                None => say(err, &format!("Error: {message}")),
            }
            *serving
        }
    };
    if let Some(serving) = serving {
        say(err, serving_change_said(serving));
    }
    FAILED
}

/// Says `line` on `err`. Nobody reading it is no reason to stop.
fn say(err: &mut dyn Write, line: &str) {
    let _ = writeln!(err, "{line}");
    let _ = err.flush();
}

/// Says why a command could not do as it was asked, in the Server's words where
/// they are the Server's, answering the status to exit with.
fn failed(error: &anyhow::Error, err: &mut dyn Write) -> u8 {
    if identity::said_identity_refusal(error, err) {
        return FAILED;
    }
    match error.downcast_ref::<SessionError>() {
        Some(refusal) => {
            say(err, &format!("Error: {}", refusal.message));
            if refusal.code == SessionErrorCode::InvalidRelayAddress {
                BAD_COMMAND_LINE
            } else {
                FAILED
            }
        }
        None => {
            say(err, &format!("Error: {error:#}"));
            FAILED
        }
    }
}

/// The Channel's Server, started as a Client starts one where none runs, which
/// is said, on standard error alone. Nothing is said where it failed but why.
async fn reach_server(config: ManagedClientConfig, err: &mut dyn Write) -> Option<ManagedClient> {
    let channel = config.channel().to_owned();
    match ManagedClient::for_one_command(config).await {
        Ok((client, started)) => {
            if let Some(health) = started {
                say(
                    err,
                    &format!(
                        "Started a Shaman server on the `{channel}` channel (pid {})",
                        health.identity.pid
                    ),
                );
            }
            Some(client)
        }
        Err(error) => {
            failed(&error, err);
            None
        }
    }
}

/// A Relay as `shaman relay list --json` says it: the command line's own shape,
/// which `docs/relay/README.md` documents, so that nothing renamed on the Server's
/// own API changes what a script reads. It holds nothing secret: no login's code.
#[derive(Debug, Serialize)]
struct ListedRelay<'a> {
    address: &'a str,
    state: &'static str,
    account: Option<ListedAccount<'a>>,
    unreachable_reason: Option<&'a str>,
    serve_through: bool,
    login_under_way: bool,
    pinned_in: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct ListedAccount<'a> {
    provider: &'a str,
    username: &'a str,
}

#[derive(Debug, Serialize)]
struct Listing<'a> {
    serving: bool,
    relays: Vec<ListedRelay<'a>>,
}

fn pending(relay: &Relay) -> bool {
    relay
        .login
        .as_ref()
        .is_some_and(|login| !login.outcome.is_settled())
}

fn listed(relay: &Relay) -> ListedRelay<'_> {
    ListedRelay {
        address: &relay.address,
        state: match relay.state {
            RelayState::LoggedIn => "logged_in",
            RelayState::LoginNeeded => "login_needed",
            RelayState::Unreachable => "unreachable",
        },
        account: relay.account.as_ref().map(|account| ListedAccount {
            provider: &account.provider,
            username: &account.username,
        }),
        unreachable_reason: relay
            .unreachable
            .as_ref()
            .map(|unreachable| unreachable.message.as_str()),
        serve_through: relay.serve_through,
        login_under_way: pending(relay),
        pinned_in: relay.pinned_in.as_deref(),
    }
}

/// What the plain listing says of `relay`: its address, how it stands and is
/// Served through, and what pins it. A login under way is said to be, and its
/// code left to `shaman relay login`, since a listing is what lands in a log.
fn listing_lines(relay: &Relay, serving: bool) -> String {
    let standing = if pending(relay) {
        format!(
            "Login under way; `shaman relay login {}` shows its code",
            relay.address
        )
    } else {
        relay_said::relay_standing(relay)
    };
    let mut lines = format!("{}\n  {standing}", relay.address);
    if let Some(serving) = relay_said::serve_through_status(relay, serving) {
        lines.push_str(&format!(" · {serving}"));
    }
    if let Some(document) = &relay.pinned_in {
        lines.push_str(&format!("\n  Pinned by serving.relays in {document}"));
    }
    lines
}

async fn list(
    client: &ManagedClient,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let serving = client.serving_standing().await?.enabled;
    let listing = client.list_relays().await?;
    if listing.relays.is_empty() && !json {
        say(
            err,
            "This server holds no relay; `shaman relay add <address>` adds one",
        );
        return Ok(SUCCESS);
    }
    let mut printed = if json {
        serde_json::to_string(&Listing {
            serving,
            relays: listing.relays.iter().map(listed).collect(),
        })?
    } else {
        listing
            .relays
            .iter()
            .map(|relay| listing_lines(relay, serving))
            .collect::<Vec<_>>()
            .join("\n")
    };
    printed.push('\n');
    out.write_all(printed.as_bytes())?;
    out.flush()?;
    Ok(SUCCESS)
}

/// Adds a Relay. Adding one held already is success: what a script asked for
/// holds, and running one twice is normal. The Server's word on it is said.
async fn add(client: &ManagedClient, address: &str, err: &mut dyn Write) -> Result<u8> {
    match client.add_relay(address).await {
        Ok(relay) => {
            say(err, &format!("Added the relay at {}", relay.address));
            say(
                err,
                &format!(
                    "Nothing connects there until `shaman relay login {}`",
                    relay.address
                ),
            );
            Ok(SUCCESS)
        }
        Err(error) => match error.downcast_ref::<SessionError>() {
            Some(refusal) if refusal.code == SessionErrorCode::RelayAlreadyAdded => {
                say(err, &refusal.message);
                Ok(SUCCESS)
            }
            _ => Err(error),
        },
    }
}

/// What a login's reader does to finish it: one line on standard output, so a
/// reader taking the first line, as `| head -1` does, has the address and the
/// code both. Should standard output take nothing, the one running this still
/// needs it, so standard error has it.
fn show_login(login: &RelayLogin, out: &mut dyn Write, err: &mut dyn Write) {
    let line = format!(
        "Visit {} and enter the code {}",
        login.verification_uri, login.user_code
    );
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        say(err, &line);
    }
}

/// The status a login that ended in `outcome` exits with.
fn login_status(outcome: &RelayLoginOutcome) -> u8 {
    match outcome {
        RelayLoginOutcome::Pending | RelayLoginOutcome::Done { .. } => SUCCESS,
        RelayLoginOutcome::Refused { reason, .. } => match reason {
            RelayLoginRefusal::Denied
            | RelayLoginRefusal::NotAdmitted
            | RelayLoginRefusal::LoginsCapReached { .. }
            | RelayLoginRefusal::Unavailable => LOGIN_REFUSED,
            RelayLoginRefusal::Expired
            | RelayLoginRefusal::Interrupted
            | RelayLoginRefusal::Unrecorded => LOGIN_LAPSED,
        },
    }
}

async fn log_in(
    client: &ManagedClient,
    address: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let mut interrupt = Interrupt::listen();
    let lead = match client.log_in_at_relay(address, false).await {
        Ok(lead) => lead,
        Err(error) => return Ok(login_not_begun(&error, address, err)),
    };
    let address = &lead.address;
    let login = match lead.standing {
        RelayLoginStanding::Standing { relay } => {
            say(err, &relay_said::login_stands(&relay));
            return Ok(SUCCESS);
        }
        RelayLoginStanding::UnderWay { login } => {
            say(err, &format!("Following the login under way at {address}"));
            login
        }
        RelayLoginStanding::Begun { login } => login,
    };
    show_login(&login, out, err);
    say(
        err,
        "Waiting for the login to end. Interrupting this leaves it under way at the server",
    );
    tokio::select! {
        ended = client.follow_relay_login(address) => Ok(match ended {
            Ok(login) => login_ended(address, &login, err),
            Err(error) => {
                say(err, &format!(
                    "Error: Stopped following the login at {address}: {error:#}. A login ends \
                     with its server; `shaman relay login {address}` says where it stands"
                ));
                FAILED
            }
        }),
        () = interrupt.arrives() => {
            say(err, &format!(
                "Left the login at {address} under way: it goes on at the server, where `shaman \
                 relay login {address}` and /relay find it"
            ));
            Ok(INTERRUPTED)
        }
    }
}

/// Ctrl+C, listened for from the moment this is made. It must be made before a
/// login's line is printed: whoever read the line may interrupt at once, and
/// nothing listening then would end the process by the signal instead.
struct Interrupt {
    #[cfg(unix)]
    signal: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    signal: Option<tokio::signal::windows::CtrlC>,
}

impl Interrupt {
    fn listen() -> Self {
        Self {
            #[cfg(unix)]
            signal: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok(),
            #[cfg(windows)]
            signal: tokio::signal::windows::ctrl_c().ok(),
        }
    }

    /// Resolves on Ctrl+C; never, should that not be listened for.
    async fn arrives(&mut self) {
        match &mut self.signal {
            Some(signal) => {
                signal.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    }
}

/// Says why no login began, as `/relay` says it, answering the status.
fn login_not_begun(error: &anyhow::Error, address: &str, err: &mut dyn Write) -> u8 {
    let Some(refusal) = error.downcast_ref::<SessionError>() else {
        return failed(error, err);
    };
    if let Some(problem) = &refusal.identity_problem {
        say(err, &format!("Error: Could not begin a login at {address}"));
        identity::say_identity_problem(problem, err);
        return FAILED;
    }
    match refusal.code {
        SessionErrorCode::InvalidRelayAddress => failed(error, err),
        SessionErrorCode::RelayNotFound => {
            say(err, &not_held(address));
            FAILED
        }
        _ => {
            say(
                err,
                &format!(
                    "Error: Could not begin a login at {address}: {}",
                    refusal.message
                ),
            );
            FAILED
        }
    }
}

/// What is said of an address the Server holds no Relay at.
fn not_held(address: &str) -> String {
    format!("Error: This server holds no relay at {address}; `shaman relay add {address}` adds it")
}

/// Says how a followed login ended, answering the status.
fn login_ended(address: &str, login: &RelayLogin, err: &mut dyn Write) -> u8 {
    if let Some(ended) = relay_said::login_ended(address, &login.outcome) {
        if ended.failed {
            say(err, &format!("Error: {}", ended.text));
        } else {
            say(err, &ended.text);
            say(
                err,
                &format!(
                    "Logging in opens nothing: `shaman relay serve-through {address} on` makes \
                     this machine reachable through this relay"
                ),
            );
        }
    }
    login_status(&login.outcome)
}

async fn serve_through(
    client: &ManagedClient,
    address: &str,
    choice: OnOff,
    err: &mut dyn Write,
) -> Result<u8> {
    let wanted = matches!(choice, OnOff::On);
    let relay = match client.set_relay_serve_through(address, wanted).await {
        Ok(relay) => relay,
        Err(error) => {
            return Ok(match error.downcast_ref::<SessionError>() {
                Some(refusal) if refusal.code == SessionErrorCode::RelayNotFound => {
                    say(err, &not_held(address));
                    FAILED
                }
                _ => failed(&error, err),
            });
        }
    };
    let serving = client.serving_standing().await?.enabled;
    say(
        err,
        &relay_said::serve_through_said(&relay, serving, TURNS_SERVING_ON),
    );
    if wanted {
        say(err, relay_said::REACHABLE);
    } else {
        say(
            err,
            &format!(
                "It stops waiting there, and its login stands: `shaman relay remove {}` forgets it",
                relay.address
            ),
        );
    }
    Ok(SUCCESS)
}

/// Removes a Relay. An address the Server does not hold is a failure, unlike
/// adding one it does: a mistyped one would leave the machine logged in where
/// the script took it to have left.
async fn remove(client: &ManagedClient, address: &str, err: &mut dyn Write) -> Result<u8> {
    let removal = match client.remove_relay(address).await {
        Ok(removal) => removal,
        Err(error) => {
            return Ok(match error.downcast_ref::<SessionError>() {
                Some(refusal) if refusal.code == SessionErrorCode::RelayNotFound => {
                    say(err, &not_held(address));
                    FAILED
                }
                _ => failed(&error, err),
            });
        }
    };
    if !removal.held_login {
        say(
            err,
            &format!("Removed {}, which held no login", removal.address),
        );
        Ok(SUCCESS)
    } else if removal.acknowledged {
        say(
            err,
            &format!(
                "Removed {}, and the relay forgot this server's login there",
                removal.address
            ),
        );
        Ok(SUCCESS)
    } else if removal.address_unusable {
        // Nothing was left undone that running it again could do.
        say(
            err,
            &format!(
                "{}, so it may still hold a login for this server, until its operator removes it",
                relay_said::removed_untold(&removal.address)
            ),
        );
        Ok(SUCCESS)
    } else {
        say(
            err,
            &format!(
                "Removed {} here; the relay did not answer, so it may still hold a login for this \
                 server, until its operator removes it",
                removal.address
            ),
        );
        Ok(REMOVAL_UNCONFIRMED)
    }
}

/// An Invite as `shaman serve invite --json` says it: the command line's own
/// shape, as [`ListedRelay`] is.
#[derive(Debug, Serialize)]
struct PrintedInvite<'a> {
    invite: &'a str,
    ways: Vec<PrintedWay>,
    short_code: Option<String>,
    capabilities: Vec<&'static str>,
    posture_ceiling: &'static str,
}

/// An Invite as post-cutover `shaman serve invite --json` prints it: full
/// `shaman-v2-` invite, offered ways, capabilities and posture ceiling, with no
/// `short_code` field and no CLI `--qr` output (ADR-0118, staged for cutover
/// #1146).
#[allow(dead_code)]
#[derive(Debug, Serialize)]
struct PrintedInviteV2<'a> {
    invite: &'a str,
    ways: Vec<PrintedWay>,
    capabilities: Vec<&'static str>,
    posture_ceiling: &'static str,
}

#[derive(Debug, Serialize)]
struct PrintedWay {
    kind: &'static str,
    address: String,
}

fn printed_way(way: &Way) -> PrintedWay {
    match way {
        Way::Direct(address) => PrintedWay {
            kind: "direct",
            address: address.to_string(),
        },
        Way::Relay(address) => PrintedWay {
            kind: "relay",
            address: address.clone(),
        },
        Way::Wsl { port } => PrintedWay {
            kind: "wsl",
            address: port.to_string(),
        },
        Way::Unknown => PrintedWay {
            kind: "unknown",
            address: String::new(),
        },
    }
}

/// What `shaman serve invite` was asked to print the Invite as.
#[derive(Clone, Copy, Debug, Default)]
struct Printing {
    /// As JSON, with its ways and short code, on standard output.
    json: bool,
    /// As a QR code too, on standard error.
    qr: bool,
}

/// What standard error is, which decides what may be shown there.
#[derive(Clone, Copy, Debug, Default)]
struct StandardError {
    /// Whether it is a terminal, rather than something that may be kept.
    terminal: bool,
    /// Whether that terminal draws colour, which a QR code needs.
    colour: bool,
    /// The terminal's columns and rows, where they can be told.
    size: Option<(u16, u16)>,
}

impl StandardError {
    fn now() -> Self {
        let terminal = std::io::stderr().is_terminal();
        Self {
            terminal,
            colour: terminal && draws_colour(),
            size: terminal
                .then(crossterm::terminal::size)
                .and_then(Result::ok)
                .and_then(told_size),
        }
    }
}

/// A terminal's size where it tells one: a pseudo-terminal nobody sized says it
/// is 0 by 0, which says nothing of how much it shows.
fn told_size((columns, rows): (u16, u16)) -> Option<(u16, u16)> {
    (columns > 0 && rows > 0).then_some((columns, rows))
}

/// Whether the console draws the escapes a QR code is coloured by. Windows draws
/// them once asked to, which this asks; everywhere else a terminal does.
fn draws_colour() -> bool {
    #[cfg(windows)]
    {
        crossterm::ansi_support::supports_ansi()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Prints what the Server issued. The Invite alone goes to standard output, and
/// its short code goes to standard error only where that is a terminal: it is as
/// secret as the Invite, and what a provisioning script keeps is its standard
/// error. `--json` carries both on standard output for whoever wants them. Its QR
/// code holds the Invite as well, so it is drawn on the same terms, last of all.
fn print_invite(
    offered: &OfferedInvite,
    printing: Printing,
    standard_error: StandardError,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let Printing { json, qr } = printing;
    let terminal = standard_error.terminal;
    if let Some(serving) = offered.serving {
        say(err, serving_change_said(serving));
    }
    for way in &offered.left_out {
        say(err, &way_left_out_said(way));
    }
    for relay in &offered.not_answering {
        say(
            err,
            &format!(
                "The relay at {} is offered but not answering now: {}",
                relay.address,
                relay_said::relay_standing(relay)
            ),
        );
    }
    let issued = &offered.issued;
    for way in &issued.ways {
        say(err, &format!("It offers {way}"));
    }
    say(
        err,
        &format!("Access for whoever redeems it: {}", offered.grant.summary()),
    );
    say(
        err,
        &format!(
            "It can be redeemed once, within {} minutes, and replaces any invite issued before it",
            offered.expires_in_seconds / 60
        ),
    );
    let short_code = issued.short_code.as_ref().map(|code| code.code.grouped());
    let mut printed = if json {
        let printed = PrintedInvite {
            invite: &issued.invite,
            ways: issued.ways.iter().map(printed_way).collect(),
            short_code: short_code.clone(),
            capabilities: peers::capability_names(&offered.grant),
            posture_ceiling: offered.grant.posture_ceiling().wire_name(),
        };
        serde_json::to_string(&printed).expect("what is printed always serializes")
    } else {
        issued.invite.0.clone()
    };
    printed.push('\n');
    if let Err(error) = out.write_all(printed.as_bytes()).and_then(|()| out.flush()) {
        // It is never said anywhere else, so it goes unread, and the next one
        // issued replaces it.
        say(
            err,
            &format!("Error: could not print the invite on standard output: {error}"),
        );
        return FAILED;
    }
    if !json && let Some(code) = short_code {
        if terminal {
            say(
                err,
                &format!(
                    "Its short code is {code}: type it in /pair on the other machine. It gets \
                     one try"
                ),
            );
        } else {
            say(
                err,
                "It has a short code too, left out as standard error is not a terminal and may \
                 be kept in a log; --json carries it on standard output",
            );
        }
    }
    if qr {
        draw_qr_code(&issued.invite.0, standard_error, err);
    }
    SUCCESS
}

/// Prints a post-cutover version 2 Invite for scriptable `shaman serve invite`
/// (ADR-0118, staged for cutover #1146).
///
/// Prints only the bare full Invite (or JSON without `short_code`) to standard
/// output and non-secret metadata to standard error, with no CLI `--qr` output
/// and no short code. Full Invites remain available independently of
/// interactive pairing.
#[allow(dead_code)]
fn print_invite_v2(
    offered: &OfferedInvite,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    if let Some(serving) = offered.serving {
        say(err, serving_change_said(serving));
    }
    for way in &offered.left_out {
        say(err, &way_left_out_said(way));
    }
    for relay in &offered.not_answering {
        say(
            err,
            &format!(
                "The relay at {} is offered but not answering now: {}",
                relay.address,
                relay_said::relay_standing(relay)
            ),
        );
    }
    let issued = &offered.issued;
    for way in &issued.ways {
        say(err, &format!("It offers {way}"));
    }
    say(
        err,
        &format!("Access for whoever redeems it: {}", offered.grant.summary()),
    );
    say(
        err,
        &format!(
            "It can be redeemed once, within {} minutes, and replaces any invite issued before it",
            offered.expires_in_seconds / 60
        ),
    );
    let mut printed = if json {
        let printed = PrintedInviteV2 {
            invite: &issued.invite,
            ways: issued.ways.iter().map(printed_way).collect(),
            capabilities: peers::capability_names(&offered.grant),
            posture_ceiling: offered.grant.posture_ceiling().wire_name(),
        };
        serde_json::to_string(&printed).expect("what is printed always serializes")
    } else {
        issued.invite.0.clone()
    };
    printed.push('\n');
    if let Err(error) = out.write_all(printed.as_bytes()).and_then(|()| out.flush()) {
        say(
            err,
            &format!("Error: could not print the invite on standard output: {error}"),
        );
        return FAILED;
    }
    SUCCESS
}

/// Draws `invite` as a QR code on standard error, once, where that is a terminal
/// with the colour and the room to show it whole, and otherwise says why not. The
/// Invite stands either way, printed on standard output.
fn draw_qr_code(invite: &str, standard_error: StandardError, err: &mut dyn Write) {
    if !standard_error.terminal {
        say(
            err,
            "Its QR code is left out, as standard error is not a terminal and may be kept in a \
             log",
        );
        return;
    }
    if !standard_error.colour {
        say(
            err,
            "Its QR code is left out, as this terminal does not draw the colours it needs",
        );
        return;
    }
    let code = match InviteQrCode::of(invite) {
        Ok(code) => code,
        Err(why) => {
            say(err, &format!("Its QR code is left out, as {why}"));
            return;
        }
    };
    // The line the shell prompts on next takes a row beneath the code.
    let (columns, rows) = (code.columns(), code.rows() + 1);
    if let Some((width, height)) = standard_error.size
        && (usize::from(width) < columns || usize::from(height) < rows)
    {
        say(
            err,
            &format!(
                "Its QR code is left out, as this terminal is too small for it: it needs {columns} \
                 columns by {rows} rows, and this one is {width} by {height}. Enlarge it and run \
                 this again for a new invite to scan"
            ),
        );
        return;
    }
    say(err, "Scan its QR code with Shaman on your phone:");
    let mut drawn = code.ansi_lines().join("\n");
    drawn.push('\n');
    // Nobody reading standard error is no failure, as nothing said there is.
    let _ = err.write_all(drawn.as_bytes()).and_then(|()| err.flush());
}

#[cfg(test)]
#[path = "../tests/support/qr_code.rs"]
mod qr_code;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        cli::qr_code::LONG_INVITE,
        protocol::{IssuedInvite, IssuedShortCode, RelayAccount, RelayUnreachable, ShortCode},
    };

    fn relay(address: &str) -> Relay {
        Relay {
            address: address.to_owned(),
            state: RelayState::LoginNeeded,
            unreachable: None,
            account: None,
            login: None,
            serve_through: false,
            login_needed_notice: None,
            pinned_in: None,
        }
    }

    fn login(outcome: RelayLoginOutcome) -> RelayLogin {
        RelayLogin {
            verification_uri: "https://example.com/device".to_owned(),
            user_code: "WDJB-MJHT".to_owned(),
            outcome,
        }
    }

    fn said(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    #[test]
    fn the_listing_is_the_command_lines_own_and_keeps_a_login_code_to_itself() {
        let under_way = Relay {
            login: Some(login(RelayLoginOutcome::Pending)),
            login_needed_notice: Some(uuid::Uuid::nil()),
            ..relay("https://a.example")
        };
        let standing = Relay {
            state: RelayState::Unreachable,
            unreachable: Some(RelayUnreachable {
                behind: None,
                message: "the relay stopped answering".to_owned(),
            }),
            account: Some(RelayAccount {
                provider: "github".to_owned(),
                username: "octocat".to_owned(),
            }),
            serve_through: true,
            pinned_in: Some("~/.config/shaman/shaman.jsonc".to_owned()),
            ..relay("https://b.example")
        };
        let printed = serde_json::to_value(Listing {
            serving: true,
            relays: vec![listed(&under_way), listed(&standing)],
        })
        .unwrap();
        assert_eq!(
            printed,
            json!({
                "serving": true,
                "relays": [
                    {
                        "address": "https://a.example",
                        "state": "login_needed",
                        "account": null,
                        "unreachable_reason": null,
                        "serve_through": false,
                        "login_under_way": true,
                        "pinned_in": null,
                    },
                    {
                        "address": "https://b.example",
                        "state": "unreachable",
                        "account": { "provider": "github", "username": "octocat" },
                        "unreachable_reason": "the relay stopped answering",
                        "serve_through": true,
                        "login_under_way": false,
                        "pinned_in": "~/.config/shaman/shaman.jsonc",
                    },
                ],
            })
        );
        assert!(!printed.to_string().contains("WDJB-MJHT"));

        let lines = listing_lines(&under_way, true);
        assert!(!lines.contains("WDJB-MJHT"), "{lines}");
        assert!(lines.contains("Login under way"), "{lines}");
        let lines = listing_lines(&standing, false);
        assert!(lines.contains("Unreachable · the relay stopped"), "{lines}");
        assert!(
            lines.contains("Serves through once serving is on"),
            "{lines}"
        );
        assert!(lines.contains("~/.config/shaman/shaman.jsonc"), "{lines}");
    }

    #[test]
    fn a_login_exits_by_how_it_ended() {
        for (reason, status) in [
            (RelayLoginRefusal::Denied, LOGIN_REFUSED),
            (RelayLoginRefusal::NotAdmitted, LOGIN_REFUSED),
            (
                RelayLoginRefusal::LoginsCapReached { limit: 3 },
                LOGIN_REFUSED,
            ),
            (RelayLoginRefusal::Unavailable, LOGIN_REFUSED),
            (RelayLoginRefusal::Expired, LOGIN_LAPSED),
            (RelayLoginRefusal::Interrupted, LOGIN_LAPSED),
            (RelayLoginRefusal::Unrecorded, LOGIN_LAPSED),
        ] {
            let outcome = RelayLoginOutcome::Refused {
                reason,
                message: "why".to_owned(),
            };
            assert_eq!(login_status(&outcome), status, "{reason:?}");
        }
        let done = RelayLoginOutcome::Done {
            account: RelayAccount {
                provider: "github".to_owned(),
                username: "octocat".to_owned(),
            },
        };
        assert_eq!(login_status(&done), SUCCESS);
    }

    fn offered(short_code: Option<ShortCode>) -> OfferedInvite {
        OfferedInvite {
            issued: IssuedInvite {
                invite: "shaman-v1-secret".into(),
                serial: 1,
                ways: vec![Way::Relay("https://a.example".to_owned())],
                short_code: short_code.map(|code| IssuedShortCode { code, serial: 1 }),
            },
            grant: crate::protocol::PeerGrantPreset::Operate.grant(),
            serving: Some(ServingChange::TurnedOn),
            left_out: Vec::new(),
            not_answering: Vec::new(),
            expires_in_seconds: 600,
        }
    }

    fn a_short_code() -> ShortCode {
        ShortCode::parse("K7QF2MXP").expect("a code from the alphabet")
    }

    #[test]
    fn a_short_code_is_shown_to_a_terminal_and_kept_from_anything_else() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = print_invite(
            &offered(Some(a_short_code())),
            Printing {
                json: false,
                qr: false,
            },
            StandardError {
                terminal: true,
                ..StandardError::default()
            },
            &mut out,
            &mut err,
        );
        assert_eq!(status, SUCCESS);
        assert_eq!(said(&out), "shaman-v1-secret\n", "the invite alone");
        assert!(said(&err).contains("K7QF-2MXP"), "{}", said(&err));
        assert!(!said(&err).contains("shaman-v1-secret"));

        let (mut out, mut err) = (Vec::new(), Vec::new());
        print_invite(
            &offered(Some(a_short_code())),
            Printing {
                json: false,
                qr: false,
            },
            StandardError {
                terminal: false,
                ..StandardError::default()
            },
            &mut out,
            &mut err,
        );
        assert_eq!(said(&out), "shaman-v1-secret\n");
        assert!(!said(&err).contains("K7QF-2MXP"), "{}", said(&err));
        assert!(said(&err).contains("--json"), "{}", said(&err));
    }

    #[test]
    fn json_carries_the_invite_and_its_short_code_on_standard_output() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        print_invite(
            &offered(Some(a_short_code())),
            Printing {
                json: true,
                qr: false,
            },
            StandardError {
                terminal: true,
                ..StandardError::default()
            },
            &mut out,
            &mut err,
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
            json!({
                "invite": "shaman-v1-secret",
                "ways": [{ "kind": "relay", "address": "https://a.example" }],
                "short_code": "K7QF-2MXP",
                "capabilities": [
                    "sessions:read",
                    "sessions:operate",
                    "filesystem:read",
                    "usage:read",
                    "forge:read",
                    "forge:write",
                ],
                "posture_ceiling": "routine",
            })
        );
        assert!(said(&out).ends_with('\n'));
        assert!(!said(&err).contains("K7QF-2MXP"));
    }

    /// A writer whose reader has gone, as a closed pipe's.
    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn an_invite_nobody_could_read_is_a_failure_and_goes_nowhere_else() {
        let mut err = Vec::new();
        let status = print_invite(
            &offered(Some(a_short_code())),
            Printing {
                json: false,
                qr: false,
            },
            StandardError {
                terminal: false,
                ..StandardError::default()
            },
            &mut Closed,
            &mut err,
        );
        assert_eq!(status, FAILED);
        assert!(said(&err).contains("could not print the invite"));
        assert!(!said(&err).contains("shaman-v1-secret"));
    }

    fn offered_long() -> OfferedInvite {
        let mut offered = offered(Some(a_short_code()));
        offered.issued.invite = LONG_INVITE.into();
        offered
    }

    fn a_terminal(size: Option<(u16, u16)>) -> StandardError {
        StandardError {
            terminal: true,
            colour: true,
            size,
        }
    }

    const QR: Printing = Printing {
        json: false,
        qr: true,
    };

    /// The lines of a code drawn on standard error, its colours taken off.
    fn drawn_code(err: &str) -> Vec<String> {
        err.lines()
            .filter(|line| line.starts_with("\x1b[38;5;16;48;5;231m"))
            .map(|line| {
                line.trim_start_matches("\x1b[38;5;16;48;5;231m")
                    .trim_end_matches("\x1b[0m")
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn a_qr_code_is_drawn_once_on_standard_error_and_reads_back_to_the_invite() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = print_invite(
            &offered_long(),
            QR,
            a_terminal(Some((200, 80))),
            &mut out,
            &mut err,
        );
        assert_eq!(status, SUCCESS);
        assert_eq!(said(&out), format!("{LONG_INVITE}\n"), "the invite alone");
        let err = said(&err);
        let code = drawn_code(&err);
        let expected = InviteQrCode::of(LONG_INVITE).unwrap();
        assert_eq!(code, expected.lines(), "drawn once, whole: {err}");
        assert_eq!(qr_code::read_back(&code).as_deref(), Some(LONG_INVITE));
        assert!(err.contains("Scan its QR code"), "{err}");
        assert!(err.ends_with("\x1b[0m\n"), "the code is last: {err:?}");
        assert!(!err.contains(LONG_INVITE), "never as text: {err}");
    }

    #[test]
    fn a_qr_code_is_drawn_beside_json_and_leaves_standard_output_as_it_was() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        print_invite(
            &offered_long(),
            Printing {
                json: true,
                qr: true,
            },
            a_terminal(None),
            &mut out,
            &mut err,
        );
        let printed = serde_json::from_slice::<serde_json::Value>(&out).unwrap();
        assert_eq!(printed["invite"], LONG_INVITE);
        assert!(!said(&out).contains('\x1b'), "{}", said(&out));
        assert!(
            !drawn_code(&said(&err)).is_empty(),
            "drawn where its size is unknown"
        );
    }

    #[test]
    fn a_terminal_too_small_for_the_qr_code_says_what_size_it_needs() {
        let code = InviteQrCode::of(LONG_INVITE).unwrap();
        let (columns, rows) = (code.columns(), code.rows() + 1);
        for size in [(columns - 1, rows), (columns, rows - 1)] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let size = (size.0 as u16, size.1 as u16);
            let status = print_invite(
                &offered_long(),
                QR,
                a_terminal(Some(size)),
                &mut out,
                &mut err,
            );
            assert_eq!(status, SUCCESS, "the invite stands, printed");
            assert_eq!(said(&out), format!("{LONG_INVITE}\n"));
            let err = said(&err);
            assert!(drawn_code(&err).is_empty(), "{err}");
            assert!(
                err.contains(&format!("it needs {columns} columns by {rows} rows")),
                "{err}"
            );
            assert!(
                err.contains(&format!("this one is {} by {}", size.0, size.1)),
                "{err}"
            );
        }
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let size = (columns as u16, rows as u16);
        print_invite(
            &offered_long(),
            QR,
            a_terminal(Some(size)),
            &mut out,
            &mut err,
        );
        assert!(!drawn_code(&said(&err)).is_empty(), "just big enough");
    }

    #[test]
    fn a_qr_code_is_kept_from_anything_but_a_terminal_that_draws_it() {
        for (standard_error, why) in [
            (StandardError::default(), "not a terminal"),
            (
                StandardError {
                    colour: false,
                    ..a_terminal(None)
                },
                "does not draw the colours",
            ),
        ] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            print_invite(&offered_long(), QR, standard_error, &mut out, &mut err);
            assert_eq!(said(&out), format!("{LONG_INVITE}\n"));
            let err = said(&err);
            assert!(!err.contains('\x1b'), "{err}");
            assert!(err.contains(why), "{err}");
        }
    }

    /// A pseudo-terminal nobody sized says it is 0 by 0, which is no size to
    /// refuse by: the code is drawn, as it is where no size can be told.
    #[test]
    fn a_terminal_that_tells_no_size_is_drawn_on_all_the_same() {
        assert_eq!(told_size((0, 0)), None);
        assert_eq!(told_size((80, 0)), None);
        assert_eq!(told_size((0, 24)), None);
        assert_eq!(told_size((80, 24)), Some((80, 24)));
    }

    #[test]
    fn an_invite_no_code_could_hold_is_noted_and_the_invite_still_stands() {
        let mut offered = offered_long();
        offered.issued.invite = "x".repeat(4000).into();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = print_invite(&offered, QR, a_terminal(None), &mut out, &mut err);
        assert_eq!(status, SUCCESS);
        let err = said(&err);
        assert!(
            err.contains("Its QR code is left out, as the invite cannot be drawn"),
            "{err}"
        );
        assert!(!err.contains("Error"), "{err}");
    }

    #[test]
    fn no_qr_code_is_drawn_unless_asked_for() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        print_invite(
            &offered_long(),
            Printing::default(),
            a_terminal(Some((200, 80))),
            &mut out,
            &mut err,
        );
        assert!(!said(&err).contains("QR"), "{}", said(&err));
        assert!(!said(&err).contains('\x1b'));
    }

    #[test]
    fn v2_scriptable_invite_prints_bare_string_or_json_without_short_code_or_qr() {
        let mut offered_v2 = offered(Some(a_short_code()));
        offered_v2.issued.invite = qr_code::SYNTHETIC_V2_LAN_RELAY.into();
        offered_v2.issued.ways = vec![
            Way::Direct("192.168.1.20:7777".parse().unwrap()),
            Way::Relay("https://relay.example.com".to_owned()),
        ];

        // Plain scriptable output: exact full invite on stdout, no secrets /
        // no short code / no QR ANSI escapes on stderr.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            print_invite_v2(&offered_v2, false, &mut out, &mut err),
            SUCCESS
        );
        assert_eq!(said(&out), format!("{}\n", qr_code::SYNTHETIC_V2_LAN_RELAY));
        let stderr_text = said(&err);
        assert!(!stderr_text.contains(qr_code::SYNTHETIC_V2_LAN_RELAY));
        assert!(!stderr_text.contains("K7QF-2MXP"));
        assert!(!stderr_text.contains("short code"));
        assert!(!stderr_text.contains("QR"));
        assert!(!stderr_text.contains('\x1b'));

        // JSON output: carries invite, ways, capabilities, posture_ceiling,
        // and explicitly omits `short_code`.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            print_invite_v2(&offered_v2, true, &mut out, &mut err),
            SUCCESS
        );
        let parsed = serde_json::from_slice::<serde_json::Value>(&out).unwrap();
        assert!(
            !parsed.as_object().unwrap().contains_key("short_code"),
            "v2 JSON must not carry short_code: {parsed}"
        );
        assert_eq!(
            parsed,
            json!({
                "invite": qr_code::SYNTHETIC_V2_LAN_RELAY,
                "ways": [
                    { "kind": "direct", "address": "192.168.1.20:7777" },
                    { "kind": "relay", "address": "https://relay.example.com" },
                ],
                "capabilities": [
                    "sessions:read",
                    "sessions:operate",
                    "filesystem:read",
                    "usage:read",
                    "forge:read",
                    "forge:write",
                ],
                "posture_ceiling": "routine",
            })
        );
        assert!(said(&out).ends_with('\n'));
        assert!(!said(&err).contains(qr_code::SYNTHETIC_V2_LAN_RELAY));
        assert!(!said(&err).contains('\x1b'));

        // Broken stdout fails cleanly without leaking the v2 invite to stderr.
        let mut err = Vec::new();
        assert_eq!(
            print_invite_v2(&offered_v2, false, &mut Closed, &mut err),
            FAILED
        );
        assert!(said(&err).contains("could not print the invite"));
        assert!(!said(&err).contains(qr_code::SYNTHETIC_V2_LAN_RELAY));
    }

    #[test]
    fn saying_something_with_nobody_reading_is_no_failure() {
        say(&mut Closed, "nobody hears this");
    }

    #[test]
    fn a_login_whose_line_cannot_be_printed_shows_it_on_standard_error() {
        let mut err = Vec::new();
        show_login(&login(RelayLoginOutcome::Pending), &mut Closed, &mut err);
        assert_eq!(
            said(&err),
            "Visit https://example.com/device and enter the code WDJB-MJHT\n"
        );
    }

    #[test]
    fn the_exit_statuses_help_says_are_the_ones_the_commands_use() {
        let help = exit_status_help();
        for (status, meaning) in EXIT_STATUSES {
            assert!(help.contains(&format!("{status:<4} {meaning}")), "{help}");
        }
        assert!(help.contains(EXIT_BY_SIGNAL), "{help}");
    }

    #[test]
    fn asking_for_no_way_at_all_needs_no_server_to_tell() {
        let arguments = InviteArguments {
            no_addresses: true,
            no_relays: true,
            relay: Vec::new(),
            wsl: false,
            grant: InviteGrantArguments::default(),
            json: false,
            qr: false,
            identity: None,
        };
        assert!(arguments.request().unwrap_err().contains("no way to offer"));
    }

    #[test]
    fn serve_invite_wsl_flag_requests_wsl_way_even_without_addresses_or_relays() {
        let wsl_only = InviteArguments {
            no_addresses: true,
            no_relays: true,
            relay: Vec::new(),
            wsl: true,
            grant: InviteGrantArguments::default(),
            json: false,
            qr: false,
            identity: None,
        };
        let req = wsl_only.request().expect("--wsl alone is valid");
        assert!(!req.addresses);
        assert_eq!(req.relays, InviteRelays::None);
        assert_eq!(req.wsl, Some(true));

        let default = InviteArguments {
            no_addresses: false,
            no_relays: false,
            relay: Vec::new(),
            wsl: false,
            grant: InviteGrantArguments::default(),
            json: false,
            qr: false,
            identity: None,
        };
        let default_req = default.request().unwrap();
        assert_eq!(default_req.wsl, None);

        let printed = printed_way(&Way::Wsl { port: 0x5348_0001 });
        assert_eq!(printed.kind, "wsl");
        assert_eq!(printed.address, 0x5348_0001u32.to_string());
    }
}
