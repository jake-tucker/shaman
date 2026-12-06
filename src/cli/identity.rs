//! `shaman server identity`: this Server's identity key, as a machine with
//! no one at its screen administers it (ADR-0096). Each command asks the
//! Channel's Server where one runs and is ready, and works on its data
//! directory itself where none runs, holding the Channel's election lock so
//! none starts meanwhile; none ever starts a Server, and none asks anything
//! on standard input (ADR-0046). `rotate` and `reset` end every Pairing and
//! Relay Login the Server has, so each says how many and does nothing
//! without `--yes`.

use std::io::Write;

use clap::{Subcommand, ValueEnum};
use fs2::FileExt as _;

use super::{FAILED, SUCCESS, say};
use crate::{
    identity_admin::IdentityAdmin,
    managed_client::{
        Administration, ManagedClientConfig, ServerStatus, channel::open_election_lock,
        running_administration,
    },
    protocol::{
        HardwareProbeOutcome, IdentityBacking, IdentityBlastRadius, IdentityCleared,
        IdentityKeyProblem, IdentityProblemDisposition, IdentityStatus, SessionError,
        SoftwareFallbackTier,
    },
};

/// This Server's identity key.
#[derive(Debug, Subcommand)]
pub enum IdentityCommand {
    /// Says where this server's identity key is kept, what this machine
    /// allows of keeping one in software, whether its hardware could keep
    /// one now, and what replacing it would end. This is the default.
    Status {
        /// Prints it as JSON on standard output.
        #[arg(long)]
        json: bool,
    },
    /// Allows this machine alone to keep a new identity key in software,
    /// where no hardware can keep it: the platform credential store
    /// (`system`) or an owner-only file in the data directory (`file`). It
    /// changes no key already kept.
    AllowSoftware {
        #[arg(value_enum)]
        tier: SoftwareTier,
    },
    /// Allows no software to keep a new identity key on this machine:
    /// hardware alone. A key already kept in software stays where it is.
    RequireHardware,
    /// Replaces this server's identity key with a new one, kept in
    /// hardware, or where SHAMAN_IDENTITY_STORE names. It ends every
    /// pairing and relay login, keeping each relay's address and whether
    /// this machine serves through it, so it does nothing without --yes.
    Rotate {
        /// Replaces it.
        #[arg(long)]
        yes: bool,
    },
    /// Starts this server again without its identity key, as one lost or
    /// refused for good needs: a new one is made when it is next needed. It
    /// ends every pairing and relay login, so it does nothing without --yes.
    Reset {
        /// Starts it again.
        #[arg(long)]
        yes: bool,
    },
}

/// Software a new identity key may be kept in.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum SoftwareTier {
    /// The platform credential store.
    System,
    /// An owner-only file in the data directory.
    File,
}

impl From<SoftwareTier> for SoftwareFallbackTier {
    fn from(tier: SoftwareTier) -> Self {
        match tier {
            SoftwareTier::System => Self::System,
            SoftwareTier::File => Self::File,
        }
    }
}

/// Runs `command`, `status` where none is given, answering the status to
/// exit with.
pub async fn identity(config: ManagedClientConfig, command: Option<IdentityCommand>) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let command = command.unwrap_or(IdentityCommand::Status { json: false });
    let reached = match Reached::now(&config).await {
        Ok(reached) => reached,
        Err(why) => {
            say(&mut err, &format!("Error: {why:#}"));
            return FAILED;
        }
    };
    let finished = match command {
        IdentityCommand::Status { json } => status(&reached, json, &mut out).await,
        IdentityCommand::AllowSoftware { tier } => {
            allow_software(&reached, tier.into(), &mut err).await
        }
        IdentityCommand::RequireHardware => require_hardware(&reached, &mut err).await,
        IdentityCommand::Rotate { yes } => rotate(&reached, yes, &mut err).await,
        IdentityCommand::Reset { yes } => reset(&reached, yes, &mut err).await,
    };
    finished.unwrap_or_else(|error| identity_failed(&error, &mut err))
}

/// What this machine's own Server says of its identity key: the `Identity:`
/// line `shaman server status` prints, read without asking any store or
/// hardware anything.
pub async fn identity_line(administration: &Administration) -> String {
    match administration.identity_status(false).await {
        Ok(status) => format!("Identity: {}", backing_said(&status, true)),
        Err(error) => format!("Identity: unknown ({error:#})"),
    }
}

/// Where the identity is administered: by the Channel's running Server, or
/// over its data directory, the Channel's election lock held.
enum Reached {
    Online(Administration),
    AtRest {
        admin: IdentityAdmin,
        _lock: std::fs::File,
    },
}

impl Reached {
    async fn now(config: &ManagedClientConfig) -> anyhow::Result<Self> {
        let (status, administration) = running_administration(config).await?;
        if let Some(administration) = administration {
            return Ok(Self::Online(administration));
        }
        if let ServerStatus::Starting(_) | ServerStatus::Stopping(_) | ServerStatus::Failed(_) =
            status
        {
            anyhow::bail!("{status}; try again once it is ready or stopped");
        }
        let runtime = config.runtime();
        runtime.create_private_runtime_dir()?;
        let lock = open_election_lock(&runtime.lock_path())?;
        if lock.try_lock_exclusive().is_err() {
            anyhow::bail!(
                "a Shaman server holds the `{}` channel but does not answer; try again once it \
                 does, or once it has stopped",
                config.channel()
            );
        }
        Ok(Self::AtRest {
            admin: IdentityAdmin::at_rest(runtime)?,
            _lock: lock,
        })
    }

    async fn status(&self, probe: bool) -> anyhow::Result<IdentityStatus> {
        match self {
            Self::Online(administration) => administration.identity_status(probe).await,
            Self::AtRest { admin, .. } => admin.status(probe).await,
        }
    }
}

async fn status(reached: &Reached, json: bool, out: &mut dyn Write) -> anyhow::Result<u8> {
    let status = reached.status(true).await?;
    let mut printed = if json {
        serde_json::to_string(&status)?
    } else {
        status_lines(&status)
    };
    printed.push('\n');
    out.write_all(printed.as_bytes())?;
    out.flush()?;
    Ok(SUCCESS)
}

/// `status` as `shaman server identity status` prints it.
fn status_lines(status: &IdentityStatus) -> String {
    let mut lines = vec![format!("Identity: {}", backing_said(status, false))];
    if let Some(fingerprint) = status.backing.fingerprint() {
        lines.push(format!("Fingerprint: {fingerprint}"));
    }
    lines.push(format!(
        "Software allowed for a new key: {}",
        match status.allow_software {
            Some(tier) => format!("{tier} ({})", tier_said(tier)),
            None => "none".to_owned(),
        }
    ));
    if let Some(chosen) = &status.shaman_identity_store_override {
        lines.push(format!(
            "SHAMAN_IDENTITY_STORE: {chosen} (a new key is kept there alone)"
        ));
    }
    if let Some(probe) = &status.hardware_probe {
        lines.push(match probe.outcome {
            HardwareProbeOutcome::Available => {
                format!("Hardware: the {} can keep a key", probe.backend)
            }
            HardwareProbeOutcome::FixableBlock
            | HardwareProbeOutcome::Unavailable
            | HardwareProbeOutcome::Transient => format!(
                "Hardware: the {} cannot keep a key now: {}. {}",
                probe.backend,
                probe.cause.as_deref().unwrap_or("it did not say why"),
                probe.remediation.as_deref().unwrap_or_default()
            )
            .trim_end()
            .to_owned(),
        });
    }
    lines.push(format!(
        "Replacing it would end: {}",
        blast_radius_said(&status.blast_radius)
    ));
    lines.join("\n")
}

/// Where the key `status` says is kept, as a reader is told: with what
/// software allows a new one, where there is none, where `with_allowance`.
fn backing_said(status: &IdentityStatus, with_allowance: bool) -> String {
    match &status.backing {
        IdentityBacking::Hardware { backend, .. } => format!("hardware-backed ({backend})"),
        IdentityBacking::Software { tier, .. } => {
            format!(
                "software-backed ({} — not hardware-backed)",
                tier_said(*tier)
            )
        }
        IdentityBacking::None => match status.allow_software {
            Some(tier) if with_allowance => {
                format!("not created yet (software fallback allowed: {tier})")
            }
            _ => "not created yet".to_owned(),
        },
    }
}

fn tier_said(tier: SoftwareFallbackTier) -> &'static str {
    match tier {
        SoftwareFallbackTier::System => "platform credential store",
        SoftwareFallbackTier::File => "owner-only file",
        SoftwareFallbackTier::Unknown => "software this Shaman does not know",
    }
}

/// `count` of what `one` names, as a reader is told it.
fn counted(count: u64, one: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        count => format!("{count} {one}s"),
    }
}

fn blast_radius_said(radius: &IdentityBlastRadius) -> String {
    format!(
        "{}, {} and {}",
        counted(radius.peers, "peer"),
        counted(radius.remotes, "remote"),
        counted(radius.relay_logins, "relay login")
    )
}

/// The risk of keeping a key in `tier`, as its user is warned before
/// allowing it.
fn tier_warning(tier: SoftwareFallbackTier) -> &'static str {
    match tier {
        SoftwareFallbackTier::System => {
            "Warning: a key kept in the platform credential store is not hardware-backed. It is \
             read into memory to be used, and same-user processes the store admits can read it \
             out and copy it to another machine."
        }
        SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => {
            "Warning: a key kept in an owner-only file is not hardware-backed. The plaintext \
             private key is stored on disk in the data directory, and travels with its \
             backups, synced directories and copies."
        }
    }
}

async fn allow_software(
    reached: &Reached,
    tier: SoftwareFallbackTier,
    err: &mut dyn Write,
) -> anyhow::Result<u8> {
    say(err, tier_warning(tier));
    let status = match reached {
        Reached::Online(administration) => administration.allow_identity_software(tier).await?,
        Reached::AtRest { admin, .. } => admin.allow_software(tier).await?,
    };
    say(
        err,
        &format!(
            "This machine now allows a new identity key to be kept in the {} where no hardware \
             can keep it. {}",
            tier_said(tier),
            kept_already(&status)
        ),
    );
    Ok(SUCCESS)
}

async fn require_hardware(reached: &Reached, err: &mut dyn Write) -> anyhow::Result<u8> {
    let status = match reached {
        Reached::Online(administration) => administration.require_identity_hardware().await?,
        Reached::AtRest { admin, .. } => admin.require_hardware().await?,
    };
    say(
        err,
        &format!(
            "This machine now allows no software to keep a new identity key. {}",
            kept_already(&status)
        ),
    );
    if let Some(hint) = move_to_hardware_hint(&status) {
        say(err, &hint);
    }
    Ok(SUCCESS)
}

/// How the software-backed key `status` says is kept is moved to hardware,
/// where it is: rotating it, unless `SHAMAN_IDENTITY_STORE` chooses software,
/// which would keep its replacement too, until it is unset.
fn move_to_hardware_hint(status: &IdentityStatus) -> Option<String> {
    if !matches!(status.backing, IdentityBacking::Software { .. }) {
        return None;
    }
    const ROTATE: &str = "`shaman server identity rotate --yes` moves it to hardware, ending \
                          every pairing and relay login";
    Some(match status.shaman_identity_store_override.as_deref() {
        Some(chosen @ ("system" | "file")) => format!(
            "SHAMAN_IDENTITY_STORE={chosen} keeps a replacement in software too: unset it for \
             this server, and then {ROTATE}"
        ),
        _ => ROTATE.to_owned(),
    })
}

/// What is said of the key kept already, which allowing software or not
/// leaves where it is.
fn kept_already(status: &IdentityStatus) -> String {
    match status.backing {
        IdentityBacking::None => "No key has been made yet.".to_owned(),
        _ => format!(
            "The key kept already stays {}.",
            backing_said(status, false)
        ),
    }
}

/// Says what `command` would end, where it was not confirmed with `--yes`,
/// answering whether it was.
async fn confirmed(
    reached: &Reached,
    yes: bool,
    command: &str,
    doing: &str,
    err: &mut dyn Write,
) -> anyhow::Result<bool> {
    if yes {
        return Ok(true);
    }
    let status = reached.status(false).await?;
    say(err, &format!("Identity: {}", backing_said(&status, true)));
    say(
        err,
        &format!(
            "Error: {doing} ends {}: each pairing must be made again with a new invite, and \
             each relay logged in at again. Relay addresses and serve-through settings are \
             kept, and local sessions are not interrupted. Run `shaman server identity \
             {command} --yes` to go ahead",
            blast_radius_said(&status.blast_radius)
        ),
    );
    Ok(false)
}

async fn rotate(reached: &Reached, yes: bool, err: &mut dyn Write) -> anyhow::Result<u8> {
    if !confirmed(
        reached,
        yes,
        "rotate",
        "Replacing this server's identity",
        err,
    )
    .await?
    {
        return Ok(FAILED);
    }
    let rotated = match reached {
        Reached::Online(administration) => administration.rotate_identity().await?,
        Reached::AtRest { admin, .. } => admin.rotate().await?,
    };
    say(
        err,
        &format!(
            "Replaced this server's identity key: it is now {}{}",
            backing_said(&rotated.status, false),
            rotated
                .status
                .backing
                .fingerprint()
                .map(|fingerprint| format!(", {fingerprint}"))
                .unwrap_or_default()
        ),
    );
    say(err, &cleared_said(&rotated.cleared));
    if matches!(reached, Reached::AtRest { .. }) {
        say(
            err,
            "No server was running, so no remote or relay was told: each may hold this server's \
             old pairing or login until it is removed there",
        );
    }
    Ok(SUCCESS)
}

async fn reset(reached: &Reached, yes: bool, err: &mut dyn Write) -> anyhow::Result<u8> {
    if !confirmed(
        reached,
        yes,
        "reset",
        "Starting this server again without its identity",
        err,
    )
    .await?
    {
        return Ok(FAILED);
    }
    let reset = match reached {
        Reached::Online(administration) => administration.reset_identity().await?,
        Reached::AtRest { admin, .. } => admin.reset().await?,
    };
    say(
        err,
        "Started this server again without its identity key: a new one is made when it is next \
         needed, and serving waits until then",
    );
    say(err, &cleared_said(&reset.cleared));
    Ok(SUCCESS)
}

fn cleared_said(cleared: &IdentityCleared) -> String {
    format!(
        "Ended {}",
        blast_radius_said(&IdentityBlastRadius {
            peers: cleared.peers_cleared,
            remotes: cleared.remotes_cleared,
            relay_logins: cleared.relay_logins_cleared,
        })
    )
}

/// Says why an identity command could not do as it was asked, answering the
/// status to exit with.
fn identity_failed(error: &anyhow::Error, err: &mut dyn Write) -> u8 {
    if let Some(problem) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<crate::serving::IdentityKeyUnavailable>())
        .map(crate::serving::IdentityKeyUnavailable::problem)
    {
        say_identity_problem(&problem, err);
        return FAILED;
    }
    super::failed(error, err)
}

/// Says why this Server's identity key could not be got, as `problem` does,
/// with what its user can do about it and the command that does it, where
/// one does.
pub(super) fn say_identity_problem(problem: &IdentityKeyProblem, err: &mut dyn Write) {
    say(err, &format!("Error: {}", capitalised(&problem.cause)));
    if !problem.remediation.is_empty() {
        say(err, &problem.remediation);
    }
    match problem.disposition {
        IdentityProblemDisposition::FallbackEligible {
            strongest_software_tier:
                tier @ (SoftwareFallbackTier::System | SoftwareFallbackTier::File),
        } => say(
            err,
            &format!(
                "To keep it in software on this machine alone: `shaman server identity \
                 allow-software {tier}`"
            ),
        ),
        IdentityProblemDisposition::ConfirmedPermanentLoss => say(
            err,
            &format!(
                "To start again with a new identity, ending {}: `shaman server identity reset \
                 --yes`",
                problem.blast_radius.as_ref().map_or_else(
                    || "every pairing and relay login".to_owned(),
                    blast_radius_said
                )
            ),
        ),
        _ => {}
    }
}

/// Says why a command failed where the Server's refusal says why in kind
/// that its identity key could not be got, answering whether it did.
pub(super) fn said_identity_refusal(error: &anyhow::Error, err: &mut dyn Write) -> bool {
    let Some(problem) = error
        .downcast_ref::<SessionError>()
        .and_then(|refusal| refusal.identity_problem.as_deref())
    else {
        return false;
    };
    say_identity_problem(problem, err);
    true
}

/// `text` with its first letter capitalised, as a sentence begins.
fn capitalised(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(backing: IdentityBacking, allow: Option<SoftwareFallbackTier>) -> IdentityStatus {
        IdentityStatus {
            backing,
            allow_software: allow,
            dismissed_software_notice_fingerprint: None,
            blast_radius: IdentityBlastRadius {
                peers: 1,
                remotes: 2,
                relay_logins: 0,
            },
            shaman_identity_store_override: None,
            hardware_probe: None,
            release_build: true,
            strongest_software_tier: None,
        }
    }

    /// The `Identity:` line names where the key is kept, by tier, and what
    /// software allows a first key where none is made yet.
    #[test]
    fn the_identity_line_names_where_the_key_is_kept() {
        let said = |backing, allow| backing_said(&status(backing, allow), true);
        assert_eq!(
            said(
                IdentityBacking::Hardware {
                    backend: "Secure Enclave".to_owned(),
                    fingerprint: "sha256:aa".to_owned(),
                },
                None
            ),
            "hardware-backed (Secure Enclave)"
        );
        assert_eq!(
            said(
                IdentityBacking::Software {
                    tier: SoftwareFallbackTier::System,
                    fingerprint: "sha256:aa".to_owned(),
                    hardware_available: false,
                    notice_dismissed: false,
                },
                None
            ),
            "software-backed (platform credential store — not hardware-backed)"
        );
        assert_eq!(
            said(
                IdentityBacking::Software {
                    tier: SoftwareFallbackTier::File,
                    fingerprint: "sha256:aa".to_owned(),
                    hardware_available: false,
                    notice_dismissed: false,
                },
                None
            ),
            "software-backed (owner-only file — not hardware-backed)"
        );
        assert_eq!(said(IdentityBacking::None, None), "not created yet");
        assert_eq!(
            said(IdentityBacking::None, Some(SoftwareFallbackTier::File)),
            "not created yet (software fallback allowed: file)"
        );
        assert_eq!(
            blast_radius_said(&status(IdentityBacking::None, None).blast_radius),
            "1 peer, 2 remotes and 0 relay logins"
        );
    }

    /// Requiring hardware of a software-backed key says how to move it
    /// there: rotating it, once `SHAMAN_IDENTITY_STORE` no longer chooses
    /// software for its replacement.
    #[test]
    fn requiring_hardware_says_how_a_software_key_moves_there() {
        let software = IdentityBacking::Software {
            tier: SoftwareFallbackTier::File,
            fingerprint: "sha256:aa".to_owned(),
            hardware_available: false,
            notice_dismissed: false,
        };
        let hint = |chosen: Option<&str>| {
            let mut status = status(software.clone(), None);
            status.shaman_identity_store_override = chosen.map(str::to_owned);
            move_to_hardware_hint(&status)
        };
        let rotate = "`shaman server identity rotate --yes` moves it to hardware, ending every \
                      pairing and relay login";
        assert_eq!(hint(None).as_deref(), Some(rotate));
        assert_eq!(hint(Some("hardware")).as_deref(), Some(rotate));
        for chosen in ["system", "file"] {
            let said = hint(Some(chosen)).unwrap();
            assert_eq!(
                said,
                format!(
                    "SHAMAN_IDENTITY_STORE={chosen} keeps a replacement in software too: unset \
                     it for this server, and then {rotate}"
                )
            );
            crate::serving::assert_lowercase_domain_terms(&said);
        }
        assert_eq!(
            move_to_hardware_hint(&status(IdentityBacking::None, None)),
            None
        );
    }

    /// A refusal for want of the key says what failed, what to do about it
    /// and the command that does it: allowing the software named, where
    /// software may keep a key, or starting again, with what that ends,
    /// where the key is lost for good. Nothing names a domain term in
    /// capitals.
    #[test]
    fn a_refusal_for_want_of_the_key_says_the_command_that_puts_it_right() {
        let said = |problem: &IdentityKeyProblem| {
            let mut err = Vec::new();
            say_identity_problem(problem, &mut err);
            String::from_utf8(err).unwrap()
        };
        let eligible = said(&IdentityKeyProblem {
            disposition: IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: SoftwareFallbackTier::System,
            },
            hardware_backend: Some("TPM 2.0".to_owned()),
            cause: "no TPM 2.0 is available here".to_owned(),
            remediation: "Turn on TPM 2.0 in the firmware settings.".to_owned(),
            blast_radius: None,
        });
        assert_eq!(
            eligible,
            "Error: No TPM 2.0 is available here\nTurn on TPM 2.0 in the firmware settings.\nTo \
             keep it in software on this machine alone: `shaman server identity allow-software \
             system`\n"
        );
        let lost = said(&IdentityKeyProblem {
            disposition: IdentityProblemDisposition::ConfirmedPermanentLoss,
            hardware_backend: Some("TPM 2.0".to_owned()),
            cause: "this server's identity key is kept in the TPM 2.0, but it refuses it"
                .to_owned(),
            remediation: String::new(),
            blast_radius: Some(IdentityBlastRadius {
                peers: 2,
                remotes: 1,
                relay_logins: 1,
            }),
        });
        assert!(
            lost.ends_with(
                "To start again with a new identity, ending 2 peers, 1 remote and 1 relay login: \
                 `shaman server identity reset --yes`\n"
            ),
            "{lost}"
        );
        crate::serving::assert_lowercase_domain_terms(&lost);
        crate::serving::assert_lowercase_domain_terms(&eligible);
        for tier in [SoftwareFallbackTier::System, SoftwareFallbackTier::File] {
            crate::serving::assert_lowercase_domain_terms(tier_warning(tier));
        }
    }
}
