//! `shaman server identity`: this Server's identity key, as a machine with
//! no one at its screen administers it (ADR-0096). Each command asks the
//! Channel's Server where one runs and is ready, and works on its data
//! directory itself where none runs, holding the Channel's election lock so
//! none starts meanwhile; none ever starts a Server, and none asks anything
//! on standard input (ADR-0046). `rotate` and `reset` end every Pairing and
//! Relay Login the Server has, so each says how many and does nothing
//! without `--yes`.

use std::{io::Write, str::FromStr};

use clap::{Subcommand, ValueEnum};
use fs2::FileExt as _;
use shaman_client_model::identity_copy::{
    LINGERING_AUTHORITY_WARNING, NO_IDENTITY_CREATED_YET, describe_local_record,
    upgrade_offer_summary,
};

use super::{BAD_COMMAND_LINE, FAILED, SUCCESS, say};
use crate::{
    identity_admin::IdentityAdmin,
    managed_client::{
        Administration, ManagedClientConfig, ServerStatus, channel::open_election_lock,
        running_administration,
    },
    protocol::{
        HardwareProbeOutcome, IdentityBacking, IdentityBlastRadius, IdentityCleared,
        IdentityKeyProblem, IdentityProblemDisposition, IdentityStatus, LocalIdentityRecordState,
        SessionError, SoftwareFallbackTier,
    },
    serving::{
        identity_custody::{
            CustodyFailure, IdentityCustody, IdentityCustodyStatus, IdentityRecordState,
            InstallMode, LoadedIdentity, PrepareRequest, ProbeCancellation, ProbeOutcome,
            ProbeReport,
        },
        identity_policy::{PqIdentityPolicy, SoftwareFallbackTier as CustodySoftwareTier},
        identity_selection::{
            IDENTITY_CONSENT_REQUIRED_EXIT_CODE, IdentityControls, SelectedTarget,
            SelectionDecision, SoftwareStoreControl, StrategyControl,
        },
        pq_replacement::{CoordinationError, CoordinationMode, PqIdentityCoordinator},
    },
};

/// Distinct CLI exit status returned when an unattended command or startup
/// requires software-only identity storage without recorded tier consent
/// (Spec #1130, #1118, #1141).
pub const IDENTITY_CONSENT_REQUIRED: u8 = IDENTITY_CONSENT_REQUIRED_EXIT_CODE;

/// Strategy requested explicitly via `--identity hardware|hybrid|software`
/// (ADR-0116, Spec #1130).
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum IdentityStrategyArg {
    /// Require hardware ML-DSA (preferring ML-DSA-87 over ML-DSA-65).
    Hardware,
    /// Require hybrid P-256 (hardware) with ML-DSA-65 (software store / TPM-sealed).
    Hybrid,
    /// Require software-only ML-DSA-87.
    Software,
}

impl From<IdentityStrategyArg> for StrategyControl {
    fn from(arg: IdentityStrategyArg) -> Self {
        match arg {
            IdentityStrategyArg::Hardware => Self::Hardware,
            IdentityStrategyArg::Hybrid => Self::Hybrid,
            IdentityStrategyArg::Software => Self::Software,
        }
    }
}

/// Parses `SHAMAN_IDENTITY_STORE` under post-quantum rules (`system` or `file`,
/// explicitly rejecting `hardware`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn parse_pq_software_store_env(
    value: Option<&str>,
) -> std::result::Result<Option<SoftwareStoreControl>, String> {
    let Some(raw) = value.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    SoftwareStoreControl::from_str(raw)
        .map(Some)
        .map_err(|err| err.to_string())
}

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
    /// Revokes consent for one software tier (`system` or `file`) on this
    /// machine alone without affecting the other tier or any working identity.
    RevokeSoftware {
        #[arg(value_enum)]
        tier: SoftwareTier,
    },
    /// Allows no software to keep a new identity key on this machine:
    /// hardware alone. A key already kept in software stays where it is.
    RequireHardware,
    /// Replaces this server's identity key with a new one, kept in
    /// hardware, or where `--identity` / `SHAMAN_IDENTITY_STORE` names. It
    /// ends every pairing and relay login, keeping each relay's address and
    /// whether this machine serves through it, so it does nothing without `--yes`.
    Rotate {
        /// Requests an exact strategy (`hardware`, `hybrid` or `software`).
        #[arg(long, value_enum)]
        identity: Option<IdentityStrategyArg>,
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
        IdentityCommand::RevokeSoftware { tier } => revoke_software(&config, tier.into(), &mut err),
        IdentityCommand::RequireHardware => require_hardware(&reached, &mut err).await,
        IdentityCommand::Rotate { identity: _, yes } => rotate(&reached, yes, &mut err).await,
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
    let record_fingerprint = status
        .record
        .as_ref()
        .and_then(LocalIdentityRecordState::fingerprint);
    if let Some(fingerprint) = record_fingerprint.or_else(|| status.backing.fingerprint()) {
        lines.push(format!("Fingerprint: {fingerprint}"));
    }
    if let Some(LocalIdentityRecordState::Present {
        software_warning: Some(warning),
        ..
    }) = &status.record
    {
        lines.push(format!("Warning: {warning}"));
    }
    if let Some(offer) = &status.upgrade_offer {
        lines.push(format!(
            "Upgrade available: {} (`{}`)",
            upgrade_offer_summary(offer),
            offer.cli_command
        ));
    }
    if let Some(consent) = status.software_consent {
        let mut allowed = Vec::new();
        if consent.system {
            allowed.push("system");
        }
        if consent.file {
            allowed.push("file");
        }
        if !allowed.is_empty() {
            lines.push(format!(
                "Software consent persisted: {}",
                allowed.join(", ")
            ));
        }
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
    // When a post-quantum marker record is present (or unreadable/unusable/unsupported),
    // lead with the actual storage then algorithm in parentheses (Spec #1130, #1123).
    if let Some(record) = &status.record {
        let use_pq_record = match record {
            LocalIdentityRecordState::Present { algorithm, .. } => algorithm != "P-256",
            LocalIdentityRecordState::Unreadable { .. }
            | LocalIdentityRecordState::Unusable { .. }
            | LocalIdentityRecordState::Unsupported { .. } => true,
            LocalIdentityRecordState::Absent => false,
        };
        if use_pq_record {
            let shown = describe_local_record(record);
            return match shown.detail {
                Some(detail) => format!("{} ({detail})", shown.summary),
                None => shown.summary,
            };
        }
    }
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
fn tier_warning(tier: SoftwareFallbackTier) -> String {
    format!(
        "Warning: {}",
        shaman_client_model::identity_copy::risk_for_tier(tier)
    )
}

async fn allow_software(
    reached: &Reached,
    tier: SoftwareFallbackTier,
    err: &mut dyn Write,
) -> anyhow::Result<u8> {
    say(err, &tier_warning(tier));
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

fn revoke_software(
    config: &ManagedClientConfig,
    tier: SoftwareFallbackTier,
    err: &mut dyn Write,
) -> anyhow::Result<u8> {
    let custody_tier = match tier {
        SoftwareFallbackTier::System => CustodySoftwareTier::System,
        SoftwareFallbackTier::File => CustodySoftwareTier::File,
        SoftwareFallbackTier::Unknown => {
            say(
                err,
                "Error: this Shaman knows no such software tier to revoke",
            );
            return Ok(BAD_COMMAND_LINE);
        }
    };
    let data_dir = config.runtime().data_dir();
    std::fs::create_dir_all(data_dir)?;
    PqIdentityPolicy::change_with(data_dir, crate::runtime::replace_private_file, |policy| {
        policy.software_consent.revoke(custody_tier);
    })?;
    say(
        err,
        &format!(
            "Revoked software consent for the {} on this machine. Any existing working identity \
             stays as it is.",
            tier_said(tier)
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
    say(err, LINGERING_AUTHORITY_WARNING);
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
    say(err, LINGERING_AUTHORITY_WARNING);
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
pub(crate) fn said_identity_refusal(error: &anyhow::Error, err: &mut dyn Write) -> bool {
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

/// Runs unattended first-use post-quantum identity selection and installation
/// (Spec #1130 "First use and custody", #1118, #1141).
///
/// - Never alters an existing working identity (loads it directly).
/// - Chooses the strongest usable hardware or hybrid strategy, naming it on `err`.
/// - Prints any warning for an explicit weaker `--identity` override on `err`.
/// - Refuses missing software consent with [`IDENTITY_CONSENT_REQUIRED`] and exact
///   remedy on `err`, leaving local sessions usable at unattended startup.
fn say_custody_failure(failure: &CustodyFailure, err: &mut dyn Write) -> u8 {
    match failure {
        CustodyFailure::Problem(problem) => {
            say(err, &format!("Error: {}", problem.cause));
            if !problem.remediation.is_empty() {
                say(err, &problem.remediation);
            }
        }
        other => say(err, &format!("Error: {other}")),
    }
    FAILED
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn run_pq_unattended_first_use(
    custody: &IdentityCustody,
    controls: IdentityControls,
    err: &mut dyn Write,
) -> std::result::Result<LoadedIdentity, u8> {
    let status = custody.status().map_err(|failure| {
        say(err, &format!("Error: {failure:#}"));
        FAILED
    })?;
    match status.record {
        IdentityRecordState::Present(_) => {
            return custody
                .load()
                .map_err(|failure| say_custody_failure(&failure, err));
        }
        IdentityRecordState::Absent => {}
        IdentityRecordState::Unreadable { problem, .. }
        | IdentityRecordState::Unusable { problem, .. } => {
            say(err, &format!("Error: {}", problem.cause));
            if !problem.remediation.is_empty() {
                say(err, &problem.remediation);
            }
            return Err(FAILED);
        }
        IdentityRecordState::Unsupported { message, .. } => {
            say(err, &format!("Error: {message}"));
            return Err(FAILED);
        }
    }

    let cancel = ProbeCancellation::new();
    let report = match custody.probe(&controls, &cancel, &mut |_| {}) {
        ProbeOutcome::Completed(report) => report,
        ProbeOutcome::Cancelled { explanation, .. } => {
            say(err, &format!("Error: {explanation}"));
            return Err(FAILED);
        }
    };
    let decision = report.evaluate(&controls, &status.policy);
    match decision {
        SelectionDecision::Ready {
            target,
            unattended_stderr_notice,
            warning,
            grants_consent,
            ..
        } => {
            if let Some(warning) = warning {
                say(err, &format!("Warning: {warning}"));
            }
            if let Some(notice) = unattended_stderr_notice {
                say(err, &notice);
            }
            let prepared = custody
                .prepare(PrepareRequest {
                    target,
                    grants_consent,
                })
                .map_err(|failure| say_custody_failure(&failure, err))?;
            let verified = custody
                .verify(prepared)
                .map_err(|failure| say_custody_failure(&failure, err))?;
            let installed = custody
                .install(verified, InstallMode::FirstUse)
                .map_err(|failure| say_custody_failure(&failure, err))?;
            Ok(installed.loaded)
        }
        SelectionDecision::Refused(refusal) => {
            say(err, &format!("Error: {}", refusal.cause));
            say(err, &refusal.remedy);
            Err(refusal.exit_code)
        }
        SelectionDecision::Remediation(rem) => {
            say(err, &format!("Error: {}", rem.detail));
            if !rem.remediation.is_empty() {
                say(err, &rem.remediation);
            }
            Err(FAILED)
        }
        SelectionDecision::Chooser(_) => {
            say(
                err,
                "Error: interactive identity selection is required but no terminal is attached",
            );
            Err(IDENTITY_CONSENT_REQUIRED)
        }
    }
}

/// Formats `shaman server identity status` output directly from post-quantum
/// [`IdentityCustodyStatus`] (zero hardware probes when `probe` is `None`).
///
/// Leads with actual storage then algorithm, prints the complete 64-hex
/// fingerprint, warns ONLY for software alone, distinguishes absent /
/// unreadable / unusable / unsupported, and prints known upgrades with their
/// CLI commands (Spec #1130, #1123).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn format_pq_identity_status(
    status: &IdentityCustodyStatus,
    probe: Option<&ProbeReport>,
    blast_radius: IdentityBlastRadius,
    store_override: Option<SoftwareStoreControl>,
) -> String {
    let mut lines = Vec::new();
    match &status.record {
        IdentityRecordState::Absent => {
            lines.push(format!("Identity: {NO_IDENTITY_CREATED_YET}"));
        }
        IdentityRecordState::Present(summary) => {
            lines.push(format!("Identity: {}", summary.summary_line));
            lines.push(format!("Fingerprint: {}", summary.fingerprint.to_hex()));
            if let Some(warning) = &summary.software_warning {
                lines.push(format!("Warning: {warning}"));
            }
        }
        IdentityRecordState::Unreadable { detail, .. } => {
            lines.push(format!(
                "Identity: saved identity record cannot be read ({detail})"
            ));
        }
        IdentityRecordState::Unsupported { message, .. } => {
            lines.push(format!("Identity: {message}"));
        }
        IdentityRecordState::Unusable { summary, problem } => {
            lines.push(format!(
                "Identity: {} — cannot be used ({})",
                summary.summary_line, problem.cause
            ));
            lines.push(format!("Fingerprint: {}", summary.fingerprint.to_hex()));
        }
    }
    if let Some(offer) = probe.and_then(|report| status.upgrade_offer(report)) {
        lines.push(format!(
            "Upgrade available: {} (`shaman server identity rotate --yes`)",
            pq_upgrade_kind_label(offer.best_available)
        ));
    }
    let mut consent = Vec::new();
    if status.policy.software_consent.system {
        consent.push("system");
    }
    if status.policy.software_consent.file {
        consent.push("file");
    }
    lines.push(format!(
        "Software consent persisted: {}",
        if consent.is_empty() {
            "none".to_owned()
        } else {
            consent.join(", ")
        }
    ));
    if let Some(store) = store_override {
        lines.push(format!(
            "SHAMAN_IDENTITY_STORE: {store} (controls software storage only; grants no consent)"
        ));
    }
    lines.push(format!(
        "Replacing it would end: {}",
        blast_radius_said(&blast_radius)
    ));
    lines.join("\n")
}

const fn pq_upgrade_kind_label(kind: shaman_identity::IdentityKind) -> &'static str {
    match kind {
        shaman_identity::IdentityKind::HardwareMlDsa87 => "hardware (ML-DSA-87)",
        shaman_identity::IdentityKind::HardwareMlDsa65 => "hardware (ML-DSA-65)",
        shaman_identity::IdentityKind::HybridMlDsa65EcdsaP256Sha512 => {
            "hybrid (P-256 with ML-DSA-65)"
        }
        shaman_identity::IdentityKind::SoftwareMlDsa87 => "software (ML-DSA-87)",
    }
}

/// Executes a post-quantum identity replacement/upgrade through
/// [`PqIdentityCoordinator`], enforcing `--yes` confirmation, preserving state
/// on failure, and printing the lingering-authority warning on success.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn run_pq_upgrade_or_rotate(
    coordinator: &PqIdentityCoordinator,
    mode: CoordinationMode,
    target: Option<SelectedTarget>,
    yes: bool,
    blast_radius: IdentityBlastRadius,
    err: &mut dyn Write,
) -> u8 {
    if !yes {
        say(
            err,
            &format!(
                "Error: Replacing this server's identity ends {}: each pairing must be made \
                 again with a new invite, and each relay logged in at again. Configured relay \
                 addresses and serve-through settings are kept, and local sessions carry on. Run \
                 `shaman server identity rotate --yes` to go ahead",
                blast_radius_said(&blast_radius)
            ),
        );
        return FAILED;
    }
    let result = match target {
        Some(target) => {
            coordinator
                .upgrade_or_rotate(
                    mode,
                    crate::serving::identity_custody::PrepareRequest {
                        target,
                        grants_consent: None,
                    },
                )
                .await
        }
        None => {
            let cancel = ProbeCancellation::new();
            coordinator
                .upgrade_to_strongest(mode, &cancel, &mut |_| {})
                .await
        }
    };
    match result {
        Ok(outcome) => {
            say(
                err,
                &format!(
                    "Replaced this server's identity: {}, {}",
                    outcome.new_identity.marker.display_summary(),
                    outcome.new_identity.fingerprint().to_hex()
                ),
            );
            say(err, outcome.lingering_authority_warning);
            SUCCESS
        }
        Err(error) => {
            match &error {
                CoordinationError::PreparationFailed(_)
                | CoordinationError::UpgradeUnavailable { .. }
                | CoordinationError::PauseFailed { .. }
                | CoordinationError::PendingLegacyMigration { .. } => {
                    say(
                        err,
                        &format!(
                            "Error: {error}. Existing identity and pairings were left unchanged."
                        ),
                    );
                }
                _ => say(err, &format!("Error: {error}")),
            }
            FAILED
        }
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
            record: None,
            upgrade_offer: None,
            software_consent: None,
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
            crate::serving::assert_lowercase_domain_terms(&tier_warning(tier));
        }
    }

    #[test]
    fn pq_software_store_env_accepts_system_and_file_and_rejects_hardware() {
        assert_eq!(parse_pq_software_store_env(None), Ok(None));
        assert_eq!(parse_pq_software_store_env(Some("")), Ok(None));
        assert_eq!(
            parse_pq_software_store_env(Some("system")),
            Ok(Some(SoftwareStoreControl::System))
        );
        assert_eq!(
            parse_pq_software_store_env(Some("file")),
            Ok(Some(SoftwareStoreControl::File))
        );
        let rejected = parse_pq_software_store_env(Some("hardware")).unwrap_err();
        assert!(rejected.contains("not `hardware`"), "{rejected}");
        assert!(rejected.contains("--identity hardware"), "{rejected}");
        crate::serving::assert_lowercase_domain_terms(&rejected);
    }

    #[test]
    fn pq_unattended_cli_names_chosen_hardware_or_hybrid_and_refuses_unconsented_software_with_distinct_code()
     {
        use std::sync::{Arc, Mutex as StdMutex};

        use crate::serving::{
            identity_custody::{
                BackendCreateTarget, BackendCreatedKey, BackendError, IdentityBackend,
                IdentityCustodyConfig, ProbeStepContext,
            },
            identity_marker::StorageReference,
            identity_selection::{
                CapabilityProbeResult, IdentityBuildKind, InteractionMode, PlatformStorageNames,
                ProbeTarget, UnsupportedReason,
            },
        };

        struct StubBackend {
            hw87: CapabilityProbeResult,
            hybrid: CapabilityProbeResult,
            sw_sys: CapabilityProbeResult,
            probes: Arc<StdMutex<usize>>,
        }

        impl IdentityBackend for StubBackend {
            fn platform_names(&self) -> PlatformStorageNames {
                PlatformStorageNames {
                    hardware: "the Secure Enclave".to_owned(),
                    hybrid: "the TPM and Windows credential store".to_owned(),
                    software_system: "the login keychain".to_owned(),
                    software_file: "an owner-only file in the data directory".to_owned(),
                }
            }

            fn is_supported_storage_platform(&self, _: &StorageReference) -> bool {
                true
            }

            fn probe_capability(
                &self,
                target: ProbeTarget,
                _: &mut ProbeStepContext<'_>,
            ) -> CapabilityProbeResult {
                *self.probes.lock().unwrap() += 1;
                match target {
                    ProbeTarget::HardwareMlDsa87 => self.hw87.clone(),
                    ProbeTarget::HardwareMlDsa65 => CapabilityProbeResult::ConfirmedUnsupported {
                        reason: UnsupportedReason::AlgorithmUnsupported,
                        detail: "hardware ML-DSA-65 is unsupported".to_owned(),
                        remedy: None,
                    },
                    ProbeTarget::Hybrid => self.hybrid.clone(),
                    ProbeTarget::SoftwareSystem => self.sw_sys.clone(),
                }
            }

            fn create(
                &self,
                target: BackendCreateTarget,
                _: &str,
            ) -> Result<BackendCreatedKey, BackendError> {
                match target {
                    BackendCreateTarget::HardwareMlDsa87 => {
                        let seed = [0x11u8; 32];
                        let sw = shaman_identity::SoftwareMlDsa87Signer::from_seed(&seed);
                        let spki = shaman_identity::Signer::identity(&sw).spki_der().to_vec();
                        let canonical = shaman_identity::CanonicalIdentity::from_parts(
                            shaman_identity::FORMAT_V1,
                            shaman_identity::IdentityStrategy::Hardware.to_byte(),
                            &spki,
                        )
                        .unwrap();
                        let signer = shaman_identity::IdentitySigner::new(
                            shaman_identity::CallbackSigner::new(canonical, move |msg| {
                                shaman_identity::Signer::sign(&sw, msg)
                            }),
                        );
                        Ok(BackendCreatedKey {
                            storage: StorageReference::MacosSecureEnclave {
                                item: crate::secret_store::ItemId::random(),
                                envelope_checksum: "aa".repeat(32),
                            },
                            signer,
                        })
                    }
                    BackendCreateTarget::SoftwareSystem => {
                        let sw = shaman_identity::SoftwareMlDsa87Signer::from_seed(&[0x22u8; 32]);
                        Ok(BackendCreatedKey {
                            storage: StorageReference::MacosKeychain {
                                item: crate::secret_store::ItemId::random(),
                            },
                            signer: shaman_identity::IdentitySigner::new(sw),
                        })
                    }
                    _ => Err(BackendError::Unsupported {
                        detail: "not configured".to_owned(),
                    }),
                }
            }

            fn open(
                &self,
                _: shaman_identity::IdentityKind,
                _: &StorageReference,
            ) -> Result<shaman_identity::IdentitySigner, BackendError> {
                Err(BackendError::Unsupported {
                    detail: "unused".to_owned(),
                })
            }

            fn delete_external(&self, _: &StorageReference) -> Result<(), BackendError> {
                Ok(())
            }
        }

        // Case 1: Hardware available -> created unattended and named on stderr.
        let dir1 = tempfile::tempdir().unwrap();
        let probes1 = Arc::new(StdMutex::new(0));
        let custody1 = IdentityCustody::new(IdentityCustodyConfig::new(
            dir1.path().to_path_buf(),
            "test",
            true,
            Arc::new(StubBackend {
                hw87: CapabilityProbeResult::Available {
                    storage_label: "the Secure Enclave".to_owned(),
                },
                hybrid: CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoHardware,
                    detail: "no hybrid".to_owned(),
                    remedy: None,
                },
                sw_sys: CapabilityProbeResult::Available {
                    storage_label: "the login keychain".to_owned(),
                },
                probes: probes1.clone(),
            }),
        ));
        let mut stderr1 = Vec::new();
        let loaded = run_pq_unattended_first_use(
            &custody1,
            IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: None,
                software_store: None,
                interaction: InteractionMode::Unattended,
            },
            &mut stderr1,
        )
        .expect("hardware should succeed unattended");
        let err_text1 = String::from_utf8(stderr1).unwrap();
        assert!(err_text1.contains("Secure Enclave"), "{err_text1}");
        assert!(err_text1.contains("ML-DSA-87"), "{err_text1}");
        crate::serving::assert_lowercase_domain_terms(&err_text1);

        // Status without probe shows actual storage + algorithm + complete 64-hex pin, no warning.
        let before_status_probes = *probes1.lock().unwrap();
        let st1 = custody1.status().unwrap();
        assert_eq!(*probes1.lock().unwrap(), before_status_probes);
        let formatted1 =
            format_pq_identity_status(&st1, None, IdentityBlastRadius::default(), None);
        assert!(
            formatted1.contains("Identity: In the Secure Enclave (ML-DSA-87)"),
            "{formatted1}"
        );
        assert!(
            formatted1.contains(&format!("Fingerprint: {}", loaded.fingerprint().to_hex())),
            "{formatted1}"
        );
        assert!(!formatted1.contains("Warning:"), "{formatted1}");

        // Case 2: Only software available without consent -> distinct exit code 6 + remedy.
        let dir2 = tempfile::tempdir().unwrap();
        let custody2 = IdentityCustody::new(IdentityCustodyConfig::new(
            dir2.path().to_path_buf(),
            "test",
            true,
            Arc::new(StubBackend {
                hw87: CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoHardware,
                    detail: "no Secure Enclave".to_owned(),
                    remedy: None,
                },
                hybrid: CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoHardware,
                    detail: "no TPM".to_owned(),
                    remedy: None,
                },
                sw_sys: CapabilityProbeResult::ConfirmedUnsupported {
                    reason: UnsupportedReason::NoPlatformStore,
                    detail: "no platform credential store".to_owned(),
                    remedy: None,
                },
                probes: Arc::new(StdMutex::new(0)),
            }),
        ));
        // SHAMAN_IDENTITY_STORE=file alone MUST refuse with distinct exit status 6!
        let mut stderr2 = Vec::new();
        let code = run_pq_unattended_first_use(
            &custody2,
            IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: None,
                software_store: Some(SoftwareStoreControl::File),
                interaction: InteractionMode::Unattended,
            },
            &mut stderr2,
        )
        .err()
        .expect("missing file consent must refuse");
        assert_eq!(code, IDENTITY_CONSENT_REQUIRED);
        let err_text2 = String::from_utf8(stderr2).unwrap();
        assert!(err_text2.contains("--identity software"), "{err_text2}");
        assert!(
            err_text2.contains("SHAMAN_IDENTITY_STORE=file"),
            "{err_text2}"
        );
        crate::serving::assert_lowercase_domain_terms(&err_text2);

        // Both --identity software AND SHAMAN_IDENTITY_STORE=file grants & persists file consent!
        let mut stderr3 = Vec::new();
        let sw_loaded = run_pq_unattended_first_use(
            &custody2,
            IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: Some(StrategyControl::Software),
                software_store: Some(SoftwareStoreControl::File),
                interaction: InteractionMode::Unattended,
            },
            &mut stderr3,
        )
        .expect("both software and file controls grant file consent");
        let st2 = custody2.status().unwrap();
        assert!(st2.policy.software_consent.file);
        assert!(!st2.policy.software_consent.system);
        let formatted2 = format_pq_identity_status(
            &st2,
            None,
            IdentityBlastRadius::default(),
            Some(SoftwareStoreControl::File),
        );
        assert!(
            formatted2.contains("Identity: In an owner-only file alone (ML-DSA-87)"),
            "{formatted2}"
        );
        assert!(formatted2.contains("Warning:"), "{formatted2}");
        assert!(
            formatted2.contains(&sw_loaded.fingerprint().to_hex()),
            "{formatted2}"
        );
        assert!(
            formatted2.contains("Software consent persisted: file"),
            "{formatted2}"
        );
        assert_eq!(
            shaman_client_model::identity_copy::UNKNOWN_IDENTITY_MESSAGE,
            "Update Shaman on this machine to recognise this identity."
        );
    }

    #[tokio::test]
    async fn pq_upgrade_requires_yes_and_failed_replacement_leaves_identity_intact() {
        use std::sync::Arc;

        use crate::serving::{
            identity_custody::{
                BackendCreateTarget, BackendCreatedKey, BackendError, IdentityBackend,
                IdentityCustodyConfig, ProbeStepContext,
            },
            identity_marker::StorageReference,
            identity_selection::{
                CapabilityProbeResult, CustodyBlockCause, IdentityBuildKind, InteractionMode,
                PlatformStorageNames, ProbeTarget, UnsupportedReason,
            },
            legacy_migration::ServerTrustTeardown,
            pq_replacement::{NoopCleanupTransport, NoopServingControl, PqIdentityCoordinator},
        };

        struct StubTeardown;

        impl ServerTrustTeardown for StubTeardown {
            fn clear_live_and_pending(&self) -> anyhow::Result<()> {
                Ok(())
            }

            fn remove_peer_owned_trees(&self, _: &[String]) -> anyhow::Result<usize> {
                Ok(0)
            }

            fn fail_remote_delegations(&self, _: &[String]) -> anyhow::Result<usize> {
                Ok(0)
            }
        }

        struct FailingUpgradeBackend;

        impl IdentityBackend for FailingUpgradeBackend {
            fn platform_names(&self) -> PlatformStorageNames {
                PlatformStorageNames {
                    hardware: "the Secure Enclave".to_owned(),
                    hybrid: "the TPM and Windows credential store".to_owned(),
                    software_system: "the login keychain".to_owned(),
                    software_file: "an owner-only file in the data directory".to_owned(),
                }
            }

            fn is_supported_storage_platform(&self, _: &StorageReference) -> bool {
                true
            }

            fn probe_capability(
                &self,
                target: ProbeTarget,
                _: &mut ProbeStepContext<'_>,
            ) -> CapabilityProbeResult {
                match target {
                    ProbeTarget::HardwareMlDsa87 => CapabilityProbeResult::Available {
                        storage_label: "the Secure Enclave".to_owned(),
                    },
                    _ => CapabilityProbeResult::ConfirmedUnsupported {
                        reason: UnsupportedReason::NoHardware,
                        detail: "unsupported".to_owned(),
                        remedy: None,
                    },
                }
            }

            fn create(
                &self,
                _: BackendCreateTarget,
                _: &str,
            ) -> Result<BackendCreatedKey, BackendError> {
                Err(BackendError::Blocked {
                    cause: CustodyBlockCause::Busy,
                    detail: "Secure Enclave busy".to_owned(),
                    remediation: "Retry shortly.".to_owned(),
                })
            }

            fn open(
                &self,
                _: shaman_identity::IdentityKind,
                _: &StorageReference,
            ) -> Result<shaman_identity::IdentitySigner, BackendError> {
                Err(BackendError::Unsupported {
                    detail: "unused".to_owned(),
                })
            }

            fn delete_external(&self, _: &StorageReference) -> Result<(), BackendError> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let custody = IdentityCustody::new(IdentityCustodyConfig::new(
            dir.path().to_path_buf(),
            "test",
            true,
            Arc::new(FailingUpgradeBackend),
        ));
        // Install an initial file-backed software identity.
        let mut init_err = Vec::new();
        let original = run_pq_unattended_first_use(
            &custody,
            IdentityControls {
                build: IdentityBuildKind::Release,
                strategy: Some(StrategyControl::Software),
                software_store: Some(SoftwareStoreControl::File),
                interaction: InteractionMode::Unattended,
            },
            &mut init_err,
        )
        .expect("initial software identity installed");

        let coordinator = PqIdentityCoordinator::new(
            custody.clone(),
            Arc::new(NoopServingControl),
            Arc::new(StubTeardown),
            Arc::new(NoopCleanupTransport),
        );

        // Without --yes -> refuses and explains re-pairing & relay login cost.
        let mut no_yes_err = Vec::new();
        let status = run_pq_upgrade_or_rotate(
            &coordinator,
            CoordinationMode::Offline,
            Some(SelectedTarget::HardwareMlDsa87),
            false,
            IdentityBlastRadius {
                peers: 2,
                remotes: 1,
                relay_logins: 1,
            },
            &mut no_yes_err,
        )
        .await;
        assert_eq!(status, FAILED);
        let msg = String::from_utf8(no_yes_err).unwrap();
        assert!(msg.contains("2 peers, 1 remote and 1 relay login"), "{msg}");
        assert!(msg.contains("rotate --yes"), "{msg}");
        crate::serving::assert_lowercase_domain_terms(&msg);

        // With --yes, failed creation leaves the original identity completely intact!
        let mut fail_err = Vec::new();
        let status = run_pq_upgrade_or_rotate(
            &coordinator,
            CoordinationMode::Offline,
            Some(SelectedTarget::HardwareMlDsa87),
            true,
            IdentityBlastRadius::default(),
            &mut fail_err,
        )
        .await;
        assert_eq!(status, FAILED);
        let fail_msg = String::from_utf8(fail_err).unwrap();
        assert!(fail_msg.contains("left unchanged"), "{fail_msg}");
        let after = custody.status().unwrap();
        match after.record {
            IdentityRecordState::Present(summary) => {
                assert_eq!(summary.fingerprint, original.fingerprint());
            }
            other => panic!("original identity must remain intact, got {other:?}"),
        }
    }
}
