//! `shaman serve peers`: the Peers this Server has enrolled, and what each may
//! do here, for a machine with no one at its screen; and what an Invite from
//! `shaman serve invite` grants, said in the same words.
//!
//! None of it asks before doing as it was told: what ends every Pairing at
//! once takes `--yes` instead. What is printed with `--json` is the command
//! line's own shape (ADR-0068), which `docs/relay/README.md` documents.

use std::io::Write;

use anyhow::{Context as _, Result};
use clap::{
    Args, Subcommand,
    builder::{PossibleValuesParser, TypedValueParser},
};
use serde::Serialize;
use time::{OffsetDateTime, macros::format_description};

use super::{BAD_COMMAND_LINE, FAILED, SUCCESS, failed, reach_server, say};
use crate::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        Peer, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, SessionTimestamp,
        StatedGrant, UpdatePeerRequest,
    },
    shown_text::{fingerprint_prefixes, folded, short_fingerprint},
};

/// The fewest characters of a Peer's fingerprint that name it.
const SHORTEST_FINGERPRINT: usize = 6;

fn presets() -> impl TypedValueParser<Value = PeerGrantPreset> {
    PossibleValuesParser::new(PeerGrantPreset::ALL.map(PeerGrantPreset::typed_name))
        .map(|name| PeerGrantPreset::named(&name).expect("every preset goes by its name"))
}

fn capabilities() -> impl TypedValueParser<Value = PeerCapability> {
    PossibleValuesParser::new(PeerCapability::ALL.map(PeerCapability::wire_name))
        .map(|name| PeerCapability::named(&name).expect("every capability goes by its name"))
}

fn ceilings() -> impl TypedValueParser<Value = PostureCeiling> {
    PossibleValuesParser::new(PostureCeiling::ALL.map(PostureCeiling::wire_name))
        .map(|name| PostureCeiling::named(&name).expect("every ceiling goes by its name"))
}

/// What whoever redeems an Invite may do here.
#[derive(Args, Debug, Default)]
pub struct InviteGrantArguments {
    /// What the peer redeeming it may do here: `observe` reads sessions,
    /// `operate` works with them as you do, and `full` lets agents there act
    /// here too. It is `operate` where nothing is said.
    #[arg(long, value_parser = presets(), conflicts_with = "capability")]
    preset: Option<PeerGrantPreset>,
    /// Allows these and nothing else, in place of a preset; repeatable.
    #[arg(long, value_name = "CAP", num_args = 1.., value_parser = capabilities())]
    capability: Vec<PeerCapability>,
    /// How far an agent may run on its own at that peer's asking: as far as
    /// the preset says, or `routine`, where nothing is said.
    #[arg(long, value_parser = ceilings())]
    posture_ceiling: Option<PostureCeiling>,
}

impl InviteGrantArguments {
    /// What was asked for and nothing else: a preset says both parts, and a
    /// part nothing says is the Server's to give.
    pub(super) fn stated(&self) -> StatedGrant {
        let preset = self.preset.map(PeerGrantPreset::unreviewed_grant);
        let named = (!self.capability.is_empty()).then(|| self.capability.clone());
        StatedGrant {
            capabilities: named.or(preset.as_ref().map(|grant| grant.capabilities().to_vec())),
            posture_ceiling: self
                .posture_ceiling
                .or(preset.map(|grant| grant.posture_ceiling())),
        }
    }

    /// Note printed on stderr when `--preset` omits `network:read` in a
    /// non-interactive terminal flow (#1290).
    pub(super) const fn unreviewed_preset_note(&self) -> Option<&'static str> {
        match self.preset {
            Some(PeerGrantPreset::Operate | PeerGrantPreset::Full) => Some(
                "Note: network:read is not granted automatically by --preset in non-interactive \
                 CLI flows; pass --capability network:read explicitly or review it in Settings.",
            ),
            _ => None,
        }
    }
}

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct PeersArguments {
    #[command(subcommand)]
    command: Option<PeersCommand>,
    /// Prints the listing as JSON on standard output, as `list --json` does.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum PeersCommand {
    /// Lists this server's peers, the servers and phones that may reach it,
    /// with what each may do here and when each was last heard from. This is
    /// the default.
    List {
        /// Prints them as JSON on standard output, as `docs/relay/README.md`
        /// documents it.
        #[arg(long)]
        json: bool,
    },
    /// Ends a peer's pairing with this server, at once and without asking: what
    /// it has open is cut, and what its agents have running here is stopped.
    #[command(alias = "revoke")]
    Remove(RemoveArguments),
    /// Changes what a peer may do here, at once and all together,
    /// without pairing again.
    #[command(override_usage = "shaman serve peers update <PEER> [OPTIONS]")]
    Update(UpdateArguments),
}

#[derive(Args, Debug)]
struct RemoveArguments {
    /// Its name, in any case, or at least 6 characters its fingerprint begins
    /// with.
    #[arg(required_unless_present = "all")]
    peer: Option<String>,
    /// Removes every one of them, and discards any invite that can still be
    /// redeemed. Serving stays as it is.
    #[arg(long, conflicts_with = "peer")]
    all: bool,
    /// Confirms `--all`.
    #[arg(long, requires = "all", conflicts_with = "peer")]
    yes: bool,
}

#[derive(Args, Debug)]
struct UpdateArguments {
    /// Its name, in any case, or at least 6 characters its fingerprint begins
    /// with.
    peer: String,
    /// Allows what a preset does, and as far: `observe` reads sessions,
    /// `operate` works with them as you do, and `full` lets agents there act
    /// here too.
    #[arg(long, value_parser = presets(), conflicts_with_all = ["capability", "clear_capabilities"])]
    preset: Option<PeerGrantPreset>,
    /// Allows these and nothing else; repeatable.
    #[arg(
        long,
        value_name = "CAP",
        num_args = 1..,
        value_parser = capabilities(),
        conflicts_with = "clear_capabilities",
    )]
    capability: Vec<PeerCapability>,
    /// Allows nothing, which pauses it: it stays paired, and may do nothing
    /// until it is allowed something.
    #[arg(long)]
    clear_capabilities: bool,
    /// Allows these too, beside what it may do already or what `--preset`
    /// says; repeatable.
    #[arg(
        long,
        value_name = "CAP",
        num_args = 1..,
        value_parser = capabilities(),
        conflicts_with_all = ["capability", "clear_capabilities"],
    )]
    add_capability: Vec<PeerCapability>,
    /// Allows these no longer; repeatable.
    #[arg(
        long,
        value_name = "CAP",
        num_args = 1..,
        value_parser = capabilities(),
        conflicts_with_all = ["capability", "clear_capabilities"],
    )]
    remove_capability: Vec<PeerCapability>,
    /// How far an agent may run on its own at that peer's asking.
    #[arg(long, value_parser = ceilings())]
    posture_ceiling: Option<PostureCeiling>,
    /// Prints it as it then is, as JSON on standard output.
    #[arg(long)]
    json: bool,
}

impl UpdateArguments {
    /// What to ask the Server for. What is added or removed is asked for as
    /// that, for the Server to change whatever the Peer holds by then. Beside a
    /// preset it changes what the preset gives instead, whatever is held, so
    /// the two are asked for as the whole they make.
    fn request(&self) -> UpdatePeerRequest {
        let (added, removed) = (&self.add_capability, &self.remove_capability);
        if let Some(preset) = self.preset {
            let unreviewed = preset.unreviewed_grant();
            let capabilities = unreviewed
                .capabilities()
                .iter()
                .chain(added)
                .filter(|capability| !removed.contains(capability))
                .copied();
            let mut request = UpdatePeerRequest::holding(capabilities);
            request.grant.posture_ceiling =
                Some(self.posture_ceiling.unwrap_or(preset.posture_ceiling()));
            return request;
        }
        let whole = self.clear_capabilities || !self.capability.is_empty();
        UpdatePeerRequest {
            grant: StatedGrant {
                capabilities: whole.then(|| self.capability.clone()),
                posture_ceiling: self.posture_ceiling,
            },
            add_capabilities: added.clone(),
            expected_revision: None,
            remove_capabilities: removed.clone(),
        }
    }

    /// Why nothing could come of this, whichever Peer it names.
    fn unaskable(&self) -> Option<String> {
        if let Some(both) = self
            .add_capability
            .iter()
            .find(|added| self.remove_capability.contains(added))
        {
            return Some(format!(
                "--add-capability and --remove-capability both name {}",
                both.wire_name()
            ));
        }
        (self.request() == UpdatePeerRequest::default()).then(|| {
            "nothing to change: name --preset, --capability, --clear-capabilities, \
             --add-capability, --remove-capability or --posture-ceiling"
                .to_owned()
        })
    }

    /// Note printed on stderr when `--preset` omits `network:read` in a
    /// non-interactive terminal flow (#1290).
    fn unreviewed_preset_note(&self) -> Option<&'static str> {
        if matches!(
            self.preset,
            Some(PeerGrantPreset::Operate | PeerGrantPreset::Full)
        ) && !self.add_capability.contains(&PeerCapability::NetworkRead)
        {
            Some(
                "Note: network:read is not granted automatically by --preset in non-interactive \
                 CLI flows; add --add-capability network:read explicitly or review it in Settings.",
            )
        } else {
            None
        }
    }
}

impl PeersCommand {
    /// Why the command line asks for nothing that could be done, which says
    /// more than clap's own word on it would.
    fn unaskable(&self) -> Option<String> {
        match self {
            Self::Remove(RemoveArguments {
                all: true,
                yes: false,
                ..
            }) => Some(
                "--all ends the pairing of every peer of this server; add --yes to do it"
                    .to_owned(),
            ),
            Self::Update(arguments) => arguments.unaskable(),
            Self::List { .. } | Self::Remove(_) => None,
        }
    }
}

/// Runs `shaman serve peers` against the Channel's Server.
pub(super) async fn peers(config: ManagedClientConfig, arguments: PeersArguments) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let command = arguments.command.unwrap_or(PeersCommand::List {
        json: arguments.json,
    });
    // Nothing needs a Server to tell this, so none is started for it.
    if let Some(why) = command.unaskable() {
        say(&mut err, &format!("error: {why}"));
        return BAD_COMMAND_LINE;
    }
    let Some(client) = reach_server(config, &mut err).await else {
        return FAILED;
    };
    let finished = match command {
        PeersCommand::List { json } => list(&client, json, &mut out, &mut err).await,
        PeersCommand::Remove(RemoveArguments {
            peer: Some(peer), ..
        }) => remove(&client, &peer, &mut err).await,
        PeersCommand::Remove(RemoveArguments { peer: None, .. }) => {
            remove_every(&client, &mut err).await
        }
        PeersCommand::Update(arguments) => update(&client, &arguments, &mut out, &mut err).await,
    };
    finished.unwrap_or_else(|error| failed(&error, &mut err))
}

/// A Peer as `shaman serve peers` says it with `--json`: the command line's own
/// shape, as [`super::ListedRelay`] is.
#[derive(Debug, Serialize)]
struct PrintedPeer<'a> {
    name: &'a str,
    fingerprint: &'a str,
    connected: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    active_paths: Vec<String>,
    behind: bool,
    capabilities: Vec<&'static str>,
    posture_ceiling: &'static str,
    paired_at: Option<String>,
    last_seen_at: Option<String>,
}

#[derive(Debug, Serialize)]
struct PrintedPeers<'a> {
    serving: bool,
    peers: Vec<PrintedPeer<'a>>,
}

/// What `peer` may do here, which its own Server always says.
fn grant_of(peer: &Peer) -> Result<PeerGrant> {
    peer.grant
        .grant()
        .with_context(|| format!("the server did not say what {} may do here", peer.name))
}

/// The Capabilities of `grant`, by the names a user types.
pub(super) fn capability_names(grant: &PeerGrant) -> Vec<&'static str> {
    grant
        .capabilities()
        .iter()
        .map(|capability| capability.wire_name())
        .collect()
}

fn printed(peer: &Peer) -> Result<PrintedPeer<'_>> {
    let grant = grant_of(peer)?;
    let in_utc = |at: Option<SessionTimestamp>| {
        at.and_then(moment)?
            .format(format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
            ))
            .ok()
    };
    Ok(PrintedPeer {
        name: &peer.name,
        fingerprint: &peer.fingerprint,
        connected: peer.connected,
        active_paths: peer
            .active_paths
            .iter()
            .map(crate::protocol::PeerActivePath::label)
            .collect(),
        behind: peer.behind,
        capabilities: capability_names(&grant),
        posture_ceiling: grant.posture_ceiling().wire_name(),
        paired_at: in_utc(peer.paired_at),
        last_seen_at: in_utc(peer.last_seen_at),
    })
}

/// `at`, in UTC, where it is a moment the calendar reaches.
fn moment(at: SessionTimestamp) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(at.0) * 1_000_000).ok()
}

/// What the plain listing says of `peer`.
fn listing_lines(peer: &Peer) -> Result<String> {
    let grant = grant_of(peer)?;
    let at = |at: Option<SessionTimestamp>| {
        at.and_then(moment)
            .and_then(|at| {
                at.format(format_description!(
                    "[year]-[month]-[day] [hour]:[minute] UTC"
                ))
                .ok()
            })
            .unwrap_or_else(|| "not recorded".to_owned())
    };
    let connected = if peer.connected {
        if peer.active_paths.is_empty() {
            "Connected".to_owned()
        } else {
            let paths = peer
                .active_paths
                .iter()
                .map(crate::protocol::PeerActivePath::label)
                .collect::<Vec<_>>()
                .join(", ");
            format!("Connected ({paths})")
        }
    } else {
        "Not connected".to_owned()
    };
    let mut lines = format!("{}\n  {connected} · {}", peer.name, grant.summary());
    if peer.behind {
        lines.push_str("\n  Too old to be let in: update Shaman there");
    }
    // A preset's name says what it allows, and where there is none this does.
    if grant.preset().is_none() && !grant.capabilities().is_empty() {
        lines.push_str(&format!(
            "\n  Allowed {}",
            capability_names(&grant).join(", ")
        ));
    }
    lines.push_str(&format!(
        "\n  Paired: {} · Last seen: {}\n  Fingerprint {}",
        at(peer.paired_at),
        at(peer.last_seen_at),
        peer.fingerprint
    ));
    Ok(lines)
}

async fn list(
    client: &ManagedClient,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let serving = client.serving_standing().await?.enabled;
    let peers = client.list_peers().await?;
    if json {
        print_json(
            &PrintedPeers {
                serving,
                peers: peers.iter().map(printed).collect::<Result<_>>()?,
            },
            out,
        )?;
        return Ok(SUCCESS);
    }
    let serving = if serving {
        "Serving is on"
    } else {
        "Serving is off, so no peer can reach this server"
    };
    let lines = std::iter::once(Ok(serving.to_owned()))
        .chain(peers.iter().map(listing_lines))
        .collect::<Result<Vec<_>>>()?
        .join("\n");
    writeln!(out, "{lines}")?;
    out.flush()?;
    if peers.is_empty() {
        say(
            err,
            "This server has no peer; `shaman serve invite` issues an invite to pair one by",
        );
    }
    Ok(SUCCESS)
}

fn print_json(printed: &impl Serialize, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "{}", serde_json::to_string(printed)?)?;
    out.flush()?;
    Ok(())
}

/// Why no one Peer is the one meant.
#[derive(Debug, PartialEq)]
enum Unresolved<'a> {
    Unknown,
    Ambiguous(Vec<&'a Peer>),
}

/// The one of `peers` that `meant` names: by its whole fingerprint, or else by
/// its name, as names are told apart, or by enough of what its fingerprint
/// begins with, whatever the case of either. One Peer's name being what
/// another's fingerprint begins with names neither.
fn resolve<'a>(peers: &'a [Peer], meant: &str) -> std::result::Result<&'a Peer, Unresolved<'a>> {
    if let Some(peer) = peers
        .iter()
        .find(|peer| peer.fingerprint.eq_ignore_ascii_case(meant))
    {
        return Ok(peer);
    }
    let name = folded(meant);
    let prefix = meant.to_ascii_lowercase();
    let mut named = peers
        .iter()
        .filter(|peer| {
            folded(&peer.name) == name
                || (prefix.len() >= SHORTEST_FINGERPRINT && peer.fingerprint.starts_with(&prefix))
        })
        .collect::<Vec<_>>();
    match named.len() {
        0 => Err(Unresolved::Unknown),
        1 => Ok(named.remove(0)),
        _ => Err(Unresolved::Ambiguous(named)),
    }
}

/// [`resolve`], saying on `err` why where no one Peer is meant.
fn resolved<'a>(peers: &'a [Peer], meant: &str, err: &mut dyn Write) -> Option<&'a Peer> {
    match resolve(peers, meant) {
        Ok(peer) => return Some(peer),
        Err(Unresolved::Unknown) => {
            let too_short = meant.len() < SHORTEST_FINGERPRINT
                && !meant.is_empty()
                && meant.chars().all(|character| character.is_ascii_hexdigit());
            say(
                err,
                &format!(
                    "Error: This server has no peer `{meant}`; `shaman serve peers` lists those it \
                     has"
                ),
            );
            if too_short {
                say(
                    err,
                    &format!(
                        "A fingerprint names one by at least {SHORTEST_FINGERPRINT} of its \
                         characters"
                    ),
                );
            }
        }
        Err(Unresolved::Ambiguous(named)) => {
            say(
                err,
                &format!(
                    "Error: `{meant}` names more than one peer; name one by what its fingerprint \
                     begins with:"
                ),
            );
            for peer in &named {
                say(
                    err,
                    &format!("  {} ({})", peer.name, telling_apart(peer, &named)),
                );
            }
        }
    }
    None
}

/// As much of `peer`'s fingerprint as names it and none of `others`.
fn telling_apart<'a>(peer: &'a Peer, others: &[&Peer]) -> &'a str {
    fingerprint_prefixes(&peer.fingerprint)
        .find(|prefix| {
            others
                .iter()
                .filter(|other| other.fingerprint.starts_with(prefix))
                .count()
                == 1
        })
        .unwrap_or(&peer.fingerprint)
}

async fn remove(client: &ManagedClient, meant: &str, err: &mut dyn Write) -> Result<u8> {
    let peers = client.list_peers().await?;
    let Some(peer) = resolved(&peers, meant, err) else {
        return Ok(FAILED);
    };
    client.remove_peer(&peer.id).await?;
    say(
        err,
        &format!(
            "Removed {} ({}): it can reach this server no longer, and whatever its agents had \
             running here is stopped",
            peer.name,
            short_fingerprint(&peer.fingerprint)
        ),
    );
    Ok(SUCCESS)
}

async fn remove_every(client: &ManagedClient, err: &mut dyn Write) -> Result<u8> {
    let ended = client.remove_every_peer().await?;
    let removed = match ended.removed {
        0 => "This server had no peer to remove".to_owned(),
        1 => "Removed the 1 peer this server had: it can reach this server no longer, and \
              whatever its agents had running here is stopped"
            .to_owned(),
        count => format!(
            "Removed all {count} peers: none can reach this server any longer, and whatever \
             their agents had running here is stopped"
        ),
    };
    say(err, &removed);
    if ended.invite_discarded {
        say(err, "The invite that stood can no longer be redeemed");
    }
    Ok(SUCCESS)
}

async fn update(
    client: &ManagedClient,
    arguments: &UpdateArguments,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let peers = client.list_peers().await?;
    let Some(peer) = resolved(&peers, &arguments.peer, err) else {
        return Ok(FAILED);
    };
    let held = grant_of(peer)?;
    let updated = client.update_peer(&peer.id, &arguments.request()).await?;
    let holds = grant_of(&updated)?;
    say(
        err,
        &format!(
            "Changed {} ({})\nAccess: {}",
            updated.name,
            short_fingerprint(&updated.fingerprint),
            holds.summary()
        ),
    );
    let agents = PeerCapability::AgentsRemote;
    if held.allows(agents) && !holds.allows(agents) {
        say(err, "Whatever its agents had running here is stopped");
    }
    if let Some(note) = arguments.unreviewed_preset_note() {
        say(err, note);
    }
    if arguments.json {
        print_json(&printed(&updated)?, out)?;
    }
    Ok(SUCCESS)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn peer(name: &str, begins: &str) -> Peer {
        let fingerprint = format!("{begins:0<64}");
        Peer {
            id: fingerprint.clone(),
            fingerprint,
            name: name.to_owned(),
            behind: false,
            connected: false,
            saved_grant: None,
            grant_revision: 0,
            active_paths: Vec::new(),
            paired_at: None,
            last_seen_at: None,
            grant: PeerGrantPreset::Operate.grant().into(),
            identity: None,
            network_sharing: Default::default(),
        }
    }

    #[test]
    fn a_peer_is_meant_by_its_name_or_enough_of_its_fingerprint_whatever_their_case() {
        let peers = [
            peer("Laptop", "ab12cd34"),
            peer("Straße", "ab12cd99"),
            peer("ab12cd34ef", "77aa01"),
        ];
        let name = |meant: &str| resolve(&peers, meant).map(|peer| peer.name.as_str());

        assert_eq!(name("laptop"), Ok("Laptop"));
        assert_eq!(name("LAPTOP"), Ok("Laptop"));
        assert_eq!(name("STRASSE"), Ok("Straße"));
        assert_eq!(name("77AA01"), Ok("ab12cd34ef"));
        assert_eq!(name("77aa01000"), Ok("ab12cd34ef"));
        assert_eq!(name("ab12cd34ef"), Ok("ab12cd34ef"), "a name is whole");
        assert_eq!(name(&peers[0].fingerprint.to_uppercase()), Ok("Laptop"));

        for unknown in ["lap", "77aa0", "77aa02", "", "é"] {
            assert_eq!(name(unknown), Err(Unresolved::Unknown), "{unknown}");
        }
        assert_eq!(
            name("ab12cd"),
            Err(Unresolved::Ambiguous(vec![&peers[0], &peers[1]]))
        );
    }

    #[test]
    fn a_name_another_fingerprint_begins_with_names_neither_and_each_is_told_apart() {
        let peers = [
            peer("facade", "0011223344"),
            peer("desk", "facade0011"),
            peer("shelf", "facade0022"),
        ];
        let mut err = Vec::new();
        assert_eq!(resolved(&peers, "facade", &mut err), None);
        let said = String::from_utf8(err).unwrap();
        for line in [
            "  facade (00112233)",
            "  desk (facade001100)",
            "  shelf (facade002200)",
        ] {
            assert!(said.lines().any(|said| said == line), "{line}: {said}");
        }
        assert_eq!(
            resolve(&peers, &peers[1].fingerprint),
            Ok(&peers[1]),
            "a whole fingerprint always names its peer"
        );
    }

    #[test]
    fn the_listing_is_the_command_lines_own_and_names_no_preset() {
        let standing = Peer {
            connected: true,
            paired_at: Some(SessionTimestamp(1_700_000_000_123)),
            last_seen_at: Some(SessionTimestamp(1_700_000_060_000)),
            ..peer("laptop", "ab12cd34")
        };
        let before = Peer {
            behind: true,
            grant: PeerGrant::new([PeerCapability::UsageRead], PostureCeiling::Ask).into(),
            ..peer("desk", "ef")
        };
        assert_eq!(
            serde_json::to_value(PrintedPeers {
                serving: true,
                peers: vec![printed(&standing).unwrap(), printed(&before).unwrap()],
            })
            .unwrap(),
            json!({
                "serving": true,
                "peers": [
                    {
                        "name": "laptop",
                        "fingerprint": standing.fingerprint,
                        "connected": true,
                        "behind": false,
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
                        "paired_at": "2023-11-14T22:13:20.123Z",
                        "last_seen_at": "2023-11-14T22:14:20.000Z",
                    },
                    {
                        "name": "desk",
                        "fingerprint": before.fingerprint,
                        "connected": false,
                        "behind": true,
                        "capabilities": ["usage:read"],
                        "posture_ceiling": "ask",
                        "paired_at": null,
                        "last_seen_at": null,
                    },
                ],
            })
        );

        assert_eq!(
            listing_lines(&standing).unwrap(),
            format!(
                "laptop\n  Connected · Operate · routine\n  Paired: 2023-11-14 22:13 UTC · Last \
                 seen: 2023-11-14 22:14 UTC\n  Fingerprint {}",
                standing.fingerprint
            )
        );
        let lines = listing_lines(&before).unwrap();
        assert!(lines.contains("Not connected · Custom · ask"), "{lines}");
        assert!(lines.contains("update Shaman there"), "{lines}");
        assert!(lines.contains("Allowed usage:read"), "{lines}");
        assert!(lines.contains("Paired: not recorded"), "{lines}");
    }
    #[test]
    fn a_peer_whose_server_says_nothing_of_its_access_is_an_error_and_never_full() {
        let unsaid = Peer {
            grant: StatedGrant::default(),
            ..peer("laptop", "ab12cd34")
        };
        for failed in [printed(&unsaid).map(drop), listing_lines(&unsaid).map(drop)] {
            let why = failed.unwrap_err().to_string();
            assert!(why.contains("did not say what laptop may do"), "{why}");
        }
    }

    #[derive(Debug, clap::Parser)]
    struct Updating {
        #[command(flatten)]
        update: UpdateArguments,
    }

    #[derive(Debug, clap::Parser)]
    struct Inviting {
        #[command(flatten)]
        grant: InviteGrantArguments,
    }

    #[test]
    fn an_update_asks_to_add_and_remove_as_that_unless_a_preset_makes_it_whole() {
        use clap::Parser as _;

        for (flags, asks) in [
            (
                &["--add-capability", "usage:read"][..],
                json!({ "add_capabilities": ["usage:read"] }),
            ),
            (
                &[
                    "--remove-capability",
                    "agents:remote",
                    "--posture-ceiling",
                    "ask",
                ],
                json!({ "posture_ceiling": "ask", "remove_capabilities": ["agents:remote"] }),
            ),
            (
                &[
                    "--preset",
                    "observe",
                    "--add-capability",
                    "usage:read",
                    "--remove-capability",
                    "sessions:read",
                ],
                json!({ "capabilities": ["usage:read"], "posture_ceiling": "ask" }),
            ),
            (&["--clear-capabilities"], json!({ "capabilities": [] })),
            (
                &["--capability", "usage:read"],
                json!({ "capabilities": ["usage:read"] }),
            ),
            (
                &["--posture-ceiling", "ask"],
                json!({ "posture_ceiling": "ask" }),
            ),
        ] {
            let arguments = [&["update", "laptop"], flags].concat();
            let request = Updating::parse_from(arguments).update.request();
            assert_eq!(serde_json::to_value(request).unwrap(), asks, "{flags:?}");
        }
    }

    #[test]
    fn an_invite_is_asked_to_grant_what_was_said_and_the_rest_is_the_servers() {
        use clap::Parser as _;

        for (flags, asks) in [
            (&[][..], json!({})),
            (
                &["--preset", "observe"],
                json!({ "capabilities": ["sessions:read"], "posture_ceiling": "ask" }),
            ),
            (
                &["--preset", "observe", "--posture-ceiling", "routine"],
                json!({ "capabilities": ["sessions:read"], "posture_ceiling": "routine" }),
            ),
            (
                &["--capability", "usage:read"],
                json!({ "capabilities": ["usage:read"] }),
            ),
            (
                &["--posture-ceiling", "ask"],
                json!({ "posture_ceiling": "ask" }),
            ),
        ] {
            let arguments = [&["invite"], flags].concat();
            let stated = Inviting::parse_from(arguments).grant.stated();
            assert_eq!(serde_json::to_value(stated).unwrap(), asks, "{flags:?}");
        }
        assert!(
            Inviting::parse_from(["invite", "--preset", "operate"])
                .grant
                .unreviewed_preset_note()
                .is_some()
        );
        assert!(
            Inviting::parse_from(["invite", "--preset", "full"])
                .grant
                .unreviewed_preset_note()
                .is_some()
        );
        assert!(
            Inviting::parse_from(["invite", "--preset", "observe"])
                .grant
                .unreviewed_preset_note()
                .is_none()
        );
        assert!(
            Inviting::parse_from(["invite"])
                .grant
                .unreviewed_preset_note()
                .is_none()
        );
    }
}
