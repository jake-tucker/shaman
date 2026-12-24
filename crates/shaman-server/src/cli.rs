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
mod preview_browser;
mod update;
mod wsl;

use std::io::Write;

mod identity;
pub(crate) use identity::ensure_cli_identity_strategy;
pub(crate) use identity::said_identity_refusal;
pub use identity::{
    IDENTITY_CONSENT_REQUIRED, IDENTITY_STORE_ENV, IdentityCommand, IdentityStrategyArg,
    SoftwareTier, enforce_identity_strategy_arg, enforce_identity_strategy_arg_for_this_build,
    identity, identity_line,
};

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;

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
pub use preview_browser::{PreviewBrowserCommand, preview_browser, preview_browser_with_io};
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
pub const EXIT_STATUSES: [(u8, &str); 8] = [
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
        IDENTITY_CONSENT_REQUIRED,
        "Creating a software-only server identity requires explicit local consent on this \
         machine; standard error names the command",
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
    /// Omits this machine's automatic direct ways (listener addresses and
    /// configured hostnames) from this invite alone.
    #[arg(long)]
    no_addresses: bool,
    /// Offers no Relay.
    #[arg(long)]
    no_relays: bool,
    /// Offers this Relay, and among Relays only those named; repeatable. It fails
    /// where the Server cannot offer one.
    #[arg(long, value_name = "ADDRESS")]
    relay: Vec<String>,
    /// Adds an invite-only direct hostname (`HOST` or `HOST:PORT`); repeatable.
    /// Bare names follow the open serving listener's port; explicit ports stay
    /// fixed TCP-only.
    #[arg(long, value_name = "HOST[:PORT]")]
    hostname: Vec<String>,
    /// Adds an explicit manual direct IP endpoint (`IP:PORT` or `[IPV6]:PORT`);
    /// repeatable.
    #[arg(long, value_name = "IP:PORT")]
    address: Vec<String>,
    /// Offers the host-only WSL way (Hyper-V / vsock) when WSL serving is enabled.
    #[arg(long)]
    wsl: bool,
    #[command(flatten)]
    grant: InviteGrantArguments,
    /// Prints the Invite, its ways and what it grants as JSON on standard
    /// output.
    #[arg(long)]
    json: bool,
    /// Requests an exact strategy (`hardware`, `hybrid` or `software`) when
    /// creating this server's identity for the first time.
    #[arg(long, value_enum)]
    identity: Option<IdentityStrategyArg>,
}

/// Validated explicit direct extras parsed from `shaman serve invite` flags.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ParsedDirectExtras {
    pub hostnames: Vec<crate::protocol::HostnameSpec>,
    pub manual_ips: Vec<crate::protocol::ManualIpEndpoint>,
}

impl InviteArguments {
    /// Parses and validates repeatable `--hostname HOST[:PORT]` and
    /// `--address IP:PORT` arguments locally using `#506`'s shared parser.
    pub fn parsed_direct_extras(&self) -> std::result::Result<ParsedDirectExtras, String> {
        use std::collections::HashSet;

        use crate::protocol::{
            DirectAddressPolicy, HostnameSpec, MAX_DIRECT_ADDRESSES, MAX_DIRECT_HOSTNAMES,
            ManualIpEndpoint,
        };

        let mut hostnames = Vec::with_capacity(self.hostname.len());
        let mut seen_hostnames = HashSet::with_capacity(self.hostname.len());
        for raw in &self.hostname {
            let spec = HostnameSpec::parse(raw)
                .map_err(|err| format!("invalid --hostname {raw:?}: {err}"))?;
            if !seen_hostnames.insert(spec.canonical_key()) {
                return Err(format!("duplicate --hostname {raw:?}"));
            }
            hostnames.push(spec);
        }
        if hostnames.len() > MAX_DIRECT_HOSTNAMES {
            return Err(format!(
                "at most {MAX_DIRECT_HOSTNAMES} --hostname entries are allowed (got {})",
                hostnames.len()
            ));
        }

        let mut manual_ips = Vec::with_capacity(self.address.len());
        let mut seen_ips = HashSet::with_capacity(self.address.len());
        for raw in &self.address {
            let ep = ManualIpEndpoint::parse(raw, DirectAddressPolicy::STANDARD)
                .map_err(|err| format!("invalid --address {raw:?}: {err}"))?;
            if !seen_ips.insert(ep.key()) {
                return Err(format!("duplicate --address {raw:?}"));
            }
            manual_ips.push(ep);
        }
        if manual_ips.len() > MAX_DIRECT_ADDRESSES {
            return Err(format!(
                "at most {MAX_DIRECT_ADDRESSES} --address entries are allowed (got {})",
                manual_ips.len()
            ));
        }

        Ok(ParsedDirectExtras {
            hostnames,
            manual_ips,
        })
    }

    /// Builds a staged Phase 1 offer from these CLI arguments against staged
    /// listener, automatic-address, configured-hostname, relay, and WSL state
    /// (Spec #1168 Phase 1, #1176).
    pub fn build_staged_offer(
        &self,
        listener_ports: Option<crate::protocol::DirectPorts>,
        automatic_ips: Vec<std::net::SocketAddr>,
        persistent_hostnames: Vec<crate::protocol::HostnameSpec>,
        relays: Vec<String>,
        wsl_port: Option<u32>,
    ) -> std::result::Result<crate::pairing::StagedOffer, String> {
        let extras = self.parsed_direct_extras()?;
        if self.no_relays && !self.relay.is_empty() {
            return Err("--no-relays offers no relay, and --relay names one to offer".to_owned());
        }
        let chosen_relays = if self.no_relays {
            Vec::new()
        } else if self.relay.is_empty() {
            relays
        } else {
            self.relay.clone()
        };
        let has_other_offerable = (listener_ports.is_some()
            && ((!self.no_addresses
                && (!automatic_ips.is_empty() || !persistent_hostnames.is_empty()))
                || !extras.hostnames.is_empty()
                || !extras.manual_ips.is_empty()))
            || !chosen_relays.is_empty();
        let chosen_wsl = if self.wsl || !has_other_offerable {
            wsl_port
        } else {
            None
        };
        crate::pairing::StagedOffer::build(&crate::pairing::StagedOfferInput {
            listener_ports,
            automatic_ips,
            persistent_hostnames,
            omit_automatic_direct: self.no_addresses,
            invite_only_hostnames: extras.hostnames,
            manual_ips: extras.manual_ips,
            relays: chosen_relays,
            wsl_port: chosen_wsl,
            policy: crate::protocol::DirectAddressPolicy::STANDARD,
        })
        .map_err(|err| err.to_string())
    }

    /// What the Server is asked for, or why nothing could come of asking, which
    /// says more than clap's own word on arguments that conflict would.
    fn request(&self) -> std::result::Result<OfferInviteRequest, String> {
        let extras = self.parsed_direct_extras()?;
        let has_direct_extras = !extras.hostnames.is_empty() || !extras.manual_ips.is_empty();
        if self.no_addresses && self.no_relays && !self.wsl && !has_direct_extras {
            return Err(
                "--no-addresses and --no-relays together leave an invite no way to offer"
                    .to_owned(),
            );
        }
        if self.no_relays && !self.relay.is_empty() {
            return Err("--no-relays offers no relay, and --relay names one to offer".to_owned());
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
            hostnames: self.hostname.clone(),
            manual_addresses: self.address.clone(),
            grant: self.grant.stated(),
        })
    }
}

/// Runs `command` against the Channel's Server, starting one as a Client would,
/// answering the status to exit with.
pub async fn relay(mut config: ManagedClientConfig, command: RelayCommand) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let store_env = std::env::var(IDENTITY_STORE_ENV).ok();
    let requested_identity = match &command {
        RelayCommand::Login { identity, .. } => *identity,
        _ => None,
    };
    if let Some(strategy) = requested_identity {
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
    let Some(client) = reach_server(config, &mut err).await else {
        return FAILED;
    };
    if let Some(strategy) = requested_identity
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

/// Passive local Serving summary printed by `shaman server status`: actual TCP
/// and UDP listener binds/ports, bind and forwarding diagnostics, LAN discovery
/// state, configured hostnames, serving relays, peer count, and all-peer
/// disclosure when the listener is open.
///
/// Strictly local administration over loopback: never dials any peer or relay
/// and never exposes discovery secrets.
pub async fn serving_status_lines(
    administration: &crate::managed_client::Administration,
) -> Vec<String> {
    let Ok(standing) = administration.serving_standing().await else {
        return Vec::new();
    };
    let serving_relays = administration
        .list_relays()
        .await
        .map(|listing| {
            listing
                .relays
                .into_iter()
                .filter(|relay| relay.serve_through && relay.state == RelayState::LoggedIn)
                .map(|relay| relay.address)
                .collect()
        })
        .unwrap_or_default();
    let peer_count = administration
        .list_peers()
        .await
        .ok()
        .map(|peers| peers.len());
    let settings = crate::protocol::ServingSettings {
        enabled: standing.enabled,
        listener: standing.opens_network_listener,
        hostnames: standing.hostnames,
        discovery: standing.discovery,
        ..Default::default()
    };
    shaman_client_model::connectivity::PassiveServingSummary::with_udp(
        &settings,
        &standing.listener,
        standing.udp_listener,
        standing.forwarding_warnings,
        serving_relays,
        peer_count,
        true,
    )
    .cli_status_lines()
}

/// Passive per-remote connectivity details and bounded redacted history printed
/// by `shaman server status` when this server has paired remotes.
///
/// Strictly local administration over loopback (`GET /v1/remotes` +
/// `GET /v1/remotes/connectivity`): never dials any peer or relay and never
/// exposes discovery secrets, tokens, or private paths (ADR-0124, #1190).
pub async fn remote_connectivity_status_lines(
    administration: &crate::managed_client::Administration,
) -> Vec<String> {
    let remotes = administration.list_remotes().await.unwrap_or_default();
    let snapshots = administration
        .remote_connectivity()
        .await
        .unwrap_or_default();
    format_remote_connectivity_lines(&remotes, &snapshots)
}

/// Formats passive per-remote connectivity details and redacted history lines
/// from locally cached remote records and connectivity snapshots.
pub fn format_remote_connectivity_lines(
    remotes: &[crate::protocol::Remote],
    snapshots: &[crate::protocol::RemoteConnectivitySnapshot],
) -> Vec<String> {
    use shaman_client_model::connectivity::{
        BrowsingDiscoveryState, PassiveRemoteDetails, PresentedWay, PresentedWayOrigin,
        PresentedWayStanding,
    };

    let mut lines = Vec::new();
    for remote in remotes {
        let ways: Vec<PresentedWay> = remote
            .ways
            .iter()
            .filter_map(|way| {
                let origin = match way {
                    crate::protocol::Way::Direct(_) => PresentedWayOrigin::AutomaticIp,
                    crate::protocol::Way::Hostname { .. } => PresentedWayOrigin::ConfiguredHostname,
                    crate::protocol::Way::Relay(_) => PresentedWayOrigin::Relay,
                    crate::protocol::Way::Wsl { .. } => PresentedWayOrigin::Wsl,
                    crate::protocol::Way::Unknown => return None,
                };
                Some(PresentedWay {
                    address: way.to_string(),
                    origin,
                    standing: PresentedWayStanding::NotChecked,
                    remedy: None,
                })
            })
            .collect();
        let mut details = PassiveRemoteDetails::from_local(
            remote,
            BrowsingDiscoveryState::Idle,
            ways,
            None,
            false,
        );
        if let Some(obs) = snapshots.iter().find(|obs| obs.remote == remote.name) {
            details = details.with_observation(obs);
        }
        lines.extend(details.cli_status_lines());
    }
    lines
}

/// Runs `command` against the Channel's Server, as [`relay`] does.
pub async fn serve(config: ManagedClientConfig, command: ServeCommand) -> u8 {
    match command {
        ServeCommand::Invite(arguments) => invite(config, arguments).await,
        ServeCommand::Pair(arguments) => pair::pair(config, arguments).await,
        ServeCommand::Peers(arguments) => peers::peers(config, arguments).await,
    }
}

async fn invite(mut config: ManagedClientConfig, arguments: InviteArguments) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    // Nothing needs a Server to tell this, so none is started for it.
    let request = match arguments.request() {
        Ok(request) => request,
        Err(why) => {
            say(&mut err, &format!("error: {why}"));
            return BAD_COMMAND_LINE;
        }
    };
    let store_env = std::env::var(IDENTITY_STORE_ENV).ok();
    if let Some(strategy) = arguments.identity {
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
    // Explain all-peer disclosure BEFORE turning serving on or issuing an
    // invite whenever the invite will have an open network listener — both
    // when already open and when serving starts off with the network listener
    // enabled, including for `--no-addresses` and relay-only invites
    // (ADR-0119, #1176).
    let pre_disclosure = match client.administration().serving_standing().await {
        Ok(standing) => disclose_before_invite(&standing, &mut err),
        Err(_) => PreInviteDisclosure::Unknown,
    };
    match client.offer_invite(request).await {
        Ok(InviteOfferAnswer::Issued(offered)) => {
            if let Ok(post_standing) = client.administration().serving_standing().await {
                for warning in &post_standing.forwarding_warnings {
                    say(&mut err, &format!("Warning: {}", warning.message()));
                }
            }
            let status = print_invite(&offered, arguments.json, pre_disclosure, &mut out, &mut err);
            if status == SUCCESS
                && let Some(note) = arguments.grant.unreviewed_preset_note()
            {
                say(&mut err, note);
            }
            status
        }
        Ok(refused) => invite_refused(&refused, &mut err),
        Err(error) => failed(&error, &mut err),
    }
}

/// Whether all-peer disclosure was already emitted before `offer_invite`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreInviteDisclosure {
    /// Printed before turning Serving on / issuing.
    PrintedBefore,
    /// Network listener is explicitly opted out or non-reachable (e.g. loopback),
    /// so turning Serving on alone does not open a network listener.
    ListenerOptedOut,
    /// Pre-issuance standing was unavailable; fall back to `OfferedInvite`.
    Unknown,
}

/// Prints all-peer disclosure BEFORE turning Serving on or issuing an invite
/// whenever the network listener is already open or will open as Serving turns
/// on (including for `--no-addresses` and relay-only invites).
fn disclose_before_invite(
    standing: &crate::protocol::ServingStanding,
    err: &mut dyn Write,
) -> PreInviteDisclosure {
    if standing.listener.reachable_by_others() || standing.opens_network_listener {
        say(err, shaman_client_model::connectivity::ALL_PEER_DISCLOSURE);
        PreInviteDisclosure::PrintedBefore
    } else {
        PreInviteDisclosure::ListenerOptedOut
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
    if let Some(code) = identity::identity_refusal_exit_code(error, err) {
        return code;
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
    let Some(login) = &login.instructions else {
        return;
    };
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
        return if matches!(
            problem.disposition,
            crate::protocol::IdentityProblemDisposition::FallbackEligible { .. }
        ) {
            IDENTITY_CONSENT_REQUIRED
        } else {
            FAILED
        };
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

/// An Invite as `shaman serve invite --json` prints it: full `shaman-v2-`
/// invite, offered ways, capabilities and posture ceiling, with no `short_code`
/// field and no CLI `--qr` output (ADR-0118).
#[derive(Debug, Serialize)]
struct PrintedInvite<'a> {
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
        Way::Hostname { host, port } => PrintedWay {
            kind: "hostname",
            address: format!("{host}:{port}"),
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

/// Prints a version 2 Invite for scriptable `shaman serve invite` (ADR-0118).
///
/// Prints only the bare full Invite (or JSON without `short_code`) to standard
/// output and non-secret metadata to standard error, with no CLI `--qr` output
/// and no short code. Full Invites remain available independently of
/// interactive pairing.
fn print_invite(
    offered: &OfferedInvite,
    json: bool,
    pre_disclosure: PreInviteDisclosure,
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
    // Emit fallback post-issuance disclosure only if it was not already
    // printed before `offer_invite` AND the listener was not opted out
    // (unless direct ways were actually issued).
    let has_direct_way = issued
        .ways
        .iter()
        .any(|way| matches!(way, Way::Direct(_) | Way::Hostname { .. }));
    let should_disclose_after = match pre_disclosure {
        PreInviteDisclosure::PrintedBefore => false,
        PreInviteDisclosure::ListenerOptedOut => has_direct_way,
        PreInviteDisclosure::Unknown => {
            has_direct_way
                || matches!(
                    offered.serving,
                    Some(ServingChange::TurnedOn | ServingChange::Recovered)
                )
        }
    };
    if should_disclose_after {
        say(err, shaman_client_model::connectivity::ALL_PEER_DISCLOSURE);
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
        let printed = PrintedInvite {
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

#[cfg(test)]
#[path = "../../../tests/support/qr_code.rs"]
mod qr_code;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::protocol::{IssuedInvite, RelayAccount, RelayUnreachable};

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
            attempt: uuid::Uuid::from_u128(1),
            instructions: Some(shaman_protocol::RelayLoginInstructions {
                verification_uri: "https://example.com/device".to_owned(),
                user_code: "WDJB-MJHT".to_owned(),
            }),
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

    fn offered() -> OfferedInvite {
        OfferedInvite {
            issued: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: qr_code::SYNTHETIC_V2_LAN_RELAY.into(),
                serial: 1,
                ways: vec![
                    Way::Direct("192.168.1.20:7777".parse().unwrap()),
                    Way::Relay("https://relay.example.com".to_owned()),
                ],
            },
            grant: crate::protocol::PeerGrantPreset::Operate.grant(),
            serving: Some(ServingChange::TurnedOn),
            left_out: Vec::new(),
            not_answering: Vec::new(),
            expires_in_seconds: 600,
        }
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
    fn v2_scriptable_invite_prints_bare_string_or_json_without_short_code_or_qr() {
        let offered_v2 = offered();

        // Plain scriptable output: exact full invite on stdout, no secrets /
        // no short code / no QR ANSI escapes on stderr.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            print_invite(
                &offered_v2,
                false,
                PreInviteDisclosure::Unknown,
                &mut out,
                &mut err,
            ),
            SUCCESS
        );
        assert_eq!(said(&out), format!("{}\n", qr_code::SYNTHETIC_V2_LAN_RELAY));
        let stderr_text = said(&err);
        assert!(!stderr_text.contains(qr_code::SYNTHETIC_V2_LAN_RELAY));
        assert!(!stderr_text.contains("short code"));
        assert!(!stderr_text.contains("QR"));
        assert!(!stderr_text.contains('\x1b'));

        // JSON output: carries invite, ways, capabilities, posture_ceiling,
        // and explicitly omits `short_code`.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            print_invite(
                &offered_v2,
                true,
                PreInviteDisclosure::Unknown,
                &mut out,
                &mut err,
            ),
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
                    "network:read",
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
            print_invite(
                &offered_v2,
                false,
                PreInviteDisclosure::Unknown,
                &mut Closed,
                &mut err,
            ),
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
            hostname: Vec::new(),
            address: Vec::new(),
            wsl: false,
            grant: InviteGrantArguments::default(),
            json: false,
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
            hostname: Vec::new(),
            address: Vec::new(),
            wsl: true,
            grant: InviteGrantArguments::default(),
            json: false,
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
            hostname: Vec::new(),
            address: Vec::new(),
            wsl: false,
            grant: InviteGrantArguments::default(),
            json: false,
            identity: None,
        };
        let default_req = default.request().unwrap();
        assert_eq!(default_req.wsl, None);

        let printed = printed_way(&Way::Wsl { port: 0x5348_0001 });
        assert_eq!(printed.kind, "wsl");
        assert_eq!(printed.address, 0x5348_0001u32.to_string());
    }

    #[test]
    fn cli_invite_accepts_repeatable_hostname_and_address_flags_and_enforces_staged_rules() {
        let args = InviteArguments {
            no_addresses: true,
            no_relays: true,
            relay: Vec::new(),
            hostname: vec![
                "Workstation".to_owned(),
                "Büro.Example.".to_owned(),
                "Edge.Example:443".to_owned(),
            ],
            address: vec!["198.51.100.10:8443".to_owned()],
            wsl: false,
            grant: InviteGrantArguments::default(),
            json: false,
            identity: None,
        };
        // Live Phase 1 cutover request forwards repeatable --hostname and --address
        // options directly to the server (#1177).
        let req = args
            .request()
            .expect("repeatable --hostname and --address accepted live");
        assert!(!req.addresses);
        assert_eq!(req.hostnames, args.hostname);
        assert_eq!(req.manual_addresses, args.address);

        // Staged offer accepts repeatable --hostname + --address with --no-addresses.
        let offer = args
            .build_staged_offer(
                Some(crate::protocol::DirectPorts::from_tcp(7777).unwrap()),
                vec!["192.168.1.20:7777".parse().unwrap()],
                vec![crate::protocol::HostnameSpec::parse("persistent.example").unwrap()],
                vec!["https://relay.example.com".to_owned()],
                None,
            )
            .unwrap();
        let addresses: Vec<String> = offer
            .display_entries()
            .into_iter()
            .map(|entry| entry.address)
            .collect();
        assert_eq!(
            addresses,
            vec![
                "198.51.100.10:8443",
                "Workstation:7777",
                "Büro.Example.:7777",
                "Edge.Example:443",
            ]
        );

        // Hostname-only invite works when listener is open and automatic ways are omitted.
        let hostname_only = InviteArguments {
            no_addresses: true,
            no_relays: true,
            relay: Vec::new(),
            hostname: vec!["desk.local".to_owned()],
            address: Vec::new(),
            wsl: false,
            grant: InviteGrantArguments::default(),
            json: false,
            identity: None,
        };
        let offer = hostname_only
            .build_staged_offer(
                Some(crate::protocol::DirectPorts::from_tcp(7777).unwrap()),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
            )
            .unwrap();
        assert_eq!(offer.display_entries().len(), 1);
        assert_eq!(offer.display_entries()[0].address, "desk.local:7777");

        // Rejects invalid hostnames, IPs in --hostname, disguised IPs, and link-local --address.
        for bad_host in ["192.168.1.20", "2130706433", "https://edge.example"] {
            let bad = InviteArguments {
                no_addresses: false,
                no_relays: false,
                relay: Vec::new(),
                hostname: vec![bad_host.to_owned()],
                address: Vec::new(),
                wsl: false,
                grant: InviteGrantArguments::default(),
                json: false,
                identity: None,
            };
            assert!(bad.parsed_direct_extras().is_err(), "{bad_host}");
        }
        for bad_addr in ["169.254.1.2:7777", "[fe80::1]:7777", "127.0.0.1:7777"] {
            let bad = InviteArguments {
                no_addresses: false,
                no_relays: false,
                relay: Vec::new(),
                hostname: Vec::new(),
                address: vec![bad_addr.to_owned()],
                wsl: false,
                grant: InviteGrantArguments::default(),
                json: false,
                identity: None,
            };
            assert!(bad.parsed_direct_extras().is_err(), "{bad_addr}");
        }

        // Listener off rejects explicit --hostname and --address extras.
        assert!(
            hostname_only
                .build_staged_offer(None, Vec::new(), Vec::new(), Vec::new(), None)
                .is_err()
        );
    }

    #[test]
    fn staged_cli_serve_invite_fixtures_parse_repeatable_hostnames_and_manual_endpoints() {
        use shaman_pairing::{
            DirectAddressPolicy, DirectPorts, HostnameSpec, ManualEndpoint, ManualIpEndpoint,
            StagedOffer, StagedOfferError, StagedOfferInput,
        };

        // Repeatable `--hostname HOST[:PORT]` + manual IP endpoint + `--no-addresses`
        // omits automatic listener IPs and persistent names while keeping explicit
        // invite-only extras and preserving original spelling for CLI output.
        let cli_hostnames = ["Workstation", "Büro.Example.", "Edge.Example:443"]
            .into_iter()
            .map(|raw| HostnameSpec::parse(raw).unwrap())
            .collect::<Vec<_>>();
        let manual_ip =
            ManualIpEndpoint::parse("198.51.100.10:8443", DirectAddressPolicy::STANDARD).unwrap();

        let offer = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(DirectPorts::from_tcp(7777).unwrap()),
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![HostnameSpec::parse("persistent.example").unwrap()],
            omit_automatic_direct: true,
            invite_only_hostnames: cli_hostnames,
            manual_ips: vec![manual_ip],
            relays: vec![],
            wsl_port: None,
            policy: DirectAddressPolicy::STANDARD,
        })
        .unwrap();

        let displayed = offer.display_entries();
        let addresses: Vec<&str> = displayed
            .iter()
            .map(|entry| entry.address.as_str())
            .collect();
        assert_eq!(
            addresses,
            vec![
                "198.51.100.10:8443",
                "Workstation:7777",
                "Büro.Example.:7777",
                "Edge.Example:443",
            ]
        );
        assert!(
            displayed
                .iter()
                .all(|entry| matches!(entry.provenance, "manual" | "invite_only")),
            "--no-addresses must omit automatic IPs and persistent hostnames from this invite"
        );

        // Unified manual endpoint CLI parsing accepts eligible IPs & hostnames
        // while rejecting URLs and disguised IPs.
        assert!(matches!(
            ManualEndpoint::parse("[2001:db8::1]:7777", DirectAddressPolicy::STANDARD),
            Ok(ManualEndpoint::Ip(_))
        ));
        assert!(
            ManualEndpoint::parse("https://edge.example:443", DirectAddressPolicy::STANDARD)
                .is_err()
        );
        assert!(ManualEndpoint::parse("2130706433:7777", DirectAddressPolicy::STANDARD).is_err());

        // While the listener is closed, BOTH bare and explicit `--hostname`
        // flags and manual IP endpoints are refused (closed listeners advertise
        // no network direct ways); relay-only offers remain valid.
        for closed in [
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("workstation.local").unwrap()],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                invite_only_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
                ..Default::default()
            },
            StagedOfferInput {
                listener_ports: None,
                manual_ips: vec![manual_ip],
                ..Default::default()
            },
        ] {
            assert_eq!(
                StagedOffer::build(&closed).unwrap_err(),
                StagedOfferError::ListenerClosedForManualDirectWays
            );
        }

        let relay_only_closed = StagedOffer::build(&StagedOfferInput {
            listener_ports: None,
            persistent_hostnames: vec![HostnameSpec::parse("edge.example:443").unwrap()],
            relays: vec!["https://relay.example".to_owned()],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(relay_only_closed.display_entries().len(), 1);
        assert_eq!(relay_only_closed.display_entries()[0].kind, "relay");
    }

    #[test]
    fn cli_disclosure_does_not_duplicate_when_printed_before_issuance_and_applies_on_listener_open()
    {
        let offered_relay_opened = OfferedInvite {
            serving: Some(ServingChange::TurnedOn),
            issued: IssuedInvite {
                direct: vec![],
                expires_at: std::time::SystemTime::now() + std::time::Duration::from_secs(600),
                invite: "shaman-v2-RELAYONLY".to_owned().into(),
                serial: 1,
                ways: vec![Way::Relay("https://relay.example.com".to_owned())],
            },
            grant: crate::protocol::PeerGrantPreset::Operate.grant(),
            left_out: Vec::new(),
            not_answering: Vec::new(),
            expires_in_seconds: 900,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            print_invite(
                &offered_relay_opened,
                false,
                PreInviteDisclosure::Unknown,
                &mut out,
                &mut err
            ),
            SUCCESS
        );
        let stderr = said(&err);
        assert_eq!(
            stderr
                .matches(shaman_client_model::connectivity::ALL_PEER_DISCLOSURE)
                .count(),
            1,
            "turning the listener on prints disclosure when pre-check was unavailable: {stderr}"
        );

        let (mut out2, mut err2) = (Vec::new(), Vec::new());
        assert_eq!(
            print_invite(
                &offered_relay_opened,
                false,
                PreInviteDisclosure::PrintedBefore,
                &mut out2,
                &mut err2
            ),
            SUCCESS
        );
        assert!(
            !said(&err2).contains(shaman_client_model::connectivity::ALL_PEER_DISCLOSURE),
            "already-disclosed pre-issuance notice is not printed a second time"
        );

        // When serving starts off with the network listener enabled,
        // `disclose_before_invite` prints disclosure BEFORE `offer_invite` turns
        // serving on and before `print_invite` runs, and never duplicates it.
        let starting_off_with_network_listener = crate::protocol::ServingStanding {
            enabled: false,
            listener: crate::protocol::ListenerState::Off,
            hostnames: Vec::new(),
            discovery: true,
            opens_network_listener: true,
            udp_listener: crate::protocol::UdpBindStatus::Off,
            forwarding_warnings: Vec::new(),
            local_discovery: crate::protocol::LocalDiscoverySnapshot::default(),
        };
        let (mut out3, mut err3) = (Vec::new(), Vec::new());
        let pre = disclose_before_invite(&starting_off_with_network_listener, &mut err3);
        assert_eq!(pre, PreInviteDisclosure::PrintedBefore);
        assert_eq!(
            print_invite(&offered_relay_opened, false, pre, &mut out3, &mut err3),
            SUCCESS
        );
        let stderr3 = said(&err3);
        let disclosure_pos = stderr3
            .find(shaman_client_model::connectivity::ALL_PEER_DISCLOSURE)
            .expect("disclosure must appear");
        let turned_on_pos = stderr3
            .find("Serving is now on")
            .expect("serving change message must appear");
        assert!(
            disclosure_pos < turned_on_pos,
            "disclosure must print BEFORE turning serving on / issuing: {stderr3}"
        );
        assert_eq!(
            stderr3
                .matches(shaman_client_model::connectivity::ALL_PEER_DISCLOSURE)
                .count(),
            1,
            "disclosure must appear exactly once: {stderr3}"
        );

        // When serving starts off and the network listener is explicitly opted
        // out (or non-reachable), neither pre-check nor post-issuance prints
        // open-listener disclosure even when Serving turns on for relay/WSL.
        let listener_opted_out = crate::protocol::ServingStanding {
            enabled: false,
            listener: crate::protocol::ListenerState::Off,
            hostnames: Vec::new(),
            discovery: true,
            opens_network_listener: false,
            udp_listener: crate::protocol::UdpBindStatus::Off,
            forwarding_warnings: Vec::new(),
            local_discovery: crate::protocol::LocalDiscoverySnapshot::default(),
        };
        let (mut out4, mut err4) = (Vec::new(), Vec::new());
        let pre4 = disclose_before_invite(&listener_opted_out, &mut err4);
        assert_eq!(pre4, PreInviteDisclosure::ListenerOptedOut);
        assert_eq!(
            print_invite(&offered_relay_opened, false, pre4, &mut out4, &mut err4),
            SUCCESS
        );
        assert!(
            !said(&err4).contains(shaman_client_model::connectivity::ALL_PEER_DISCLOSURE),
            "opted-out listener must not print open-listener disclosure even when Serving turns on: {}",
            said(&err4)
        );
    }

    #[test]
    fn format_remote_connectivity_lines_separates_fields_overlapping_connections_remedies_and_redacted_history()
     {
        use crate::protocol::{
            ActiveConnectionDetail, ConnectivityHistory, ConnectivityTransitionKind, PeerGrant,
            PeerGrantPreset, Remote, RemoteAttemptDetail, RemoteConnectivitySnapshot,
            RemoteDiagnosticReason, RemoteStatus, ServingPathKind, Way,
        };
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        assert!(
            format_remote_connectivity_lines(&[], &[]).is_empty(),
            "empty remotes produce no extra CLI lines"
        );

        let mut history = ConnectivityHistory::default();
        history.record(
            "studio-mac",
            ConnectivityTransitionKind::Fallback,
            Some(ServingPathKind::DirectTcp),
            RemoteDiagnosticReason::UdpDidNotAnswer,
            1_000,
        );
        let entries = history.entries_for_remote("studio-mac", 6_000);
        let redacted_copy = RemoteConnectivitySnapshot::format_redacted_history_copy(&entries);

        let mut remote = Remote {
            edit_revision: Default::default(),
            name: "studio-mac".to_owned(),
            fingerprint: "abcd1234ef567890".to_owned(),
            icon: None,
            status: RemoteStatus::Available,
            ways: vec![
                Way::Direct(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(192, 168, 1, 44)),
                    7791,
                )),
                Way::Relay("https://relay.example.com".to_owned()),
            ],
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        };
        remote.hear_grant(Some(PeerGrantPreset::Operate.grant()));

        let snapshot = RemoteConnectivitySnapshot {
            remote: "studio-mac".to_owned(),
            selected_work_path: Some(ServingPathKind::DirectTcp),
            connections: vec![ActiveConnectionDetail {
                path: ServingPathKind::DirectTcp,
                connections: 2,
                carrying_selected_work: true,
                this_device_carrier: None,
                remote_carrier: None,
            }],
            validated_backup: None,
            attempts: vec![RemoteAttemptDetail {
                label: "Trying direct HTTP/3".to_owned(),
            }],
            way_checks: Vec::new(),
            last_check_age_ms: Some(12_000),
            udp_suppressed: true,
            diagnostic_reason: Some(RemoteDiagnosticReason::UdpDidNotAnswer),
            network_report: None,
            history: entries,
            redacted_history_copy: redacted_copy,
        };

        let out = format_remote_connectivity_lines(&[remote.clone()], &[snapshot]).join("\n");
        assert!(
            out.contains("Remote studio-mac: Connected · Access:"),
            "{out}"
        );
        assert!(
            out.contains("Carrying selected work: Direct · TCP"),
            "{out}"
        );
        assert!(
            out.contains(
                "Active connections: Direct · TCP · 2 connections · carrying selected work"
            ),
            "same-kind overlapping connections must be shown via shared label: {out}"
        );
        assert!(out.contains("Attempts: Trying direct HTTP/3"), "{out}");
        assert!(out.contains("Checked 12s ago"), "{out}");
        assert!(
            out.contains("Offered ways: 192.168.1.44:7791, Relay https://relay.example.com"),
            "{out}"
        );
        assert!(out.contains("UDP didn't answer"), "{out}");
        assert!(
            out.contains("Shaman connectivity history (redacted)"),
            "{out}"
        );
        let history_section = out
            .split("Shaman connectivity history (redacted)")
            .nth(1)
            .expect("redacted history present");
        assert!(
            !history_section.contains("studio-mac")
                && !history_section.contains("192.168.1.44")
                && !history_section.contains("abcd1234"),
            "redacted history section must exclude remote names, IPs, and fingerprints: {history_section}"
        );

        // Listener-closed remedy surfaces with ordinary English capitalization ("serving settings").
        let mut paused_remote = remote;
        paused_remote.hear_grant(Some(PeerGrant::new(
            [],
            crate::protocol::PostureCeiling::Routine,
        )));
        let closed_snapshot = RemoteConnectivitySnapshot {
            remote: "studio-mac".to_owned(),
            selected_work_path: None,
            connections: Vec::new(),
            validated_backup: None,
            attempts: Vec::new(),
            way_checks: Vec::new(),
            last_check_age_ms: None,
            udp_suppressed: false,
            diagnostic_reason: Some(RemoteDiagnosticReason::ListenerClosed),
            network_report: None,
            history: Vec::new(),
            redacted_history_copy: String::new(),
        };
        let closed_out =
            format_remote_connectivity_lines(&[paused_remote], &[closed_snapshot]).join("\n");
        assert!(
            closed_out.contains("Access: Access paused"),
            "paused access is shown separately from connection state: {closed_out}"
        );
        assert!(
            closed_out.contains("in serving settings there"),
            "listener-closed remedy must use lowercase 'serving settings': {closed_out}"
        );
        assert!(
            !closed_out.contains("Serving settings"),
            "must never capitalise domain terms mid-sentence: {closed_out}"
        );
    }
}
