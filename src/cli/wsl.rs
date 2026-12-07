//! `shaman wsl`: non-interactive CLI driving the Windows Server's loopback
//! `Administration` WSL routes (Spec #1034 Sections 5, 6, 8; ADR-0096; ADR-0103;
//! ADR-0104).
//!
//! Never prompts on standard input. Requested output (and `--json`) goes to
//! standard output; progress, warnings, default-distro selection notices, and
//! errors go to standard error.
//!
//! On macOS and Linux, the `shaman wsl` clap definition still compiles (hidden
//! from `shaman --help`) so cross-platform flag parsing is tested everywhere,
//! while invoking any `shaman wsl ...` command exits immediately with status 1
//! and prints [`UNSUPPORTED_PLATFORM_MESSAGE`] to standard error.

use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Serialize;
use shaman_client_model::identity_copy::{risk_for_tier, wsl_risk_for_tier};

use super::{
    BAD_COMMAND_LINE, FAILED, INTERRUPTED, Interrupt, NOT_UPDATED, SUCCESS, SoftwareTier, failed,
    reach_server, say,
};
use crate::{
    managed_client::{ConnectStage, ManagedClient, ManagedClientConfig, ManagedEvent},
    protocol::{
        IdentityKeyProblem, Outlook, SessionError, SessionErrorCode, SoftwareFallbackTier,
        update::ManualGuidance,
        wsl::{
            WslBrokenReason, WslDistroSnapshot, WslDistroState, WslHostState,
            WslIdentityConsentDecision, WslIdentityConsentKind, WslIdentityConsentPrompt,
            WslIdentityConsentTarget, WslPairBackRequest, WslPairBackResponse, WslPostSetupHandoff,
            WslSetupOutcome, WslSetupPhase, WslSetupRequest, WslSnapshot, WslStoppedKind,
            WslUpdateOutcome, WslUpdateRequest,
        },
    },
};

/// Exact message printed to stderr when `shaman wsl ...` is invoked on macOS or Linux.
pub const UNSUPPORTED_PLATFORM_MESSAGE: &str = "shaman wsl is only available on Windows";

/// How long to wait when probing busy sessions on a running WSL2 remote before
/// refusing an unconfirmed `shaman wsl update`.
const BUSY_SESSION_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Windows WSL2 discovery, bootstrap, lifecycle, and update commands.
#[derive(Debug, Subcommand)]
pub enum WslCommand {
    /// Discovers and lists host WSL state and installed distributions without waking stopped ones.
    List {
        /// Prints the WSL snapshot as JSON on standard output.
        #[arg(long)]
        json: bool,
    },
    /// Sets up a WSL2 distribution as a paired Shaman remote.
    Setup(WslSetupArguments),
    /// Shows host WSL state, distribution supervision and pairing state, update availability, and diagnostics.
    Status {
        /// Optional WSL distribution name to inspect.
        distro: Option<String>,
        /// Prints the status as JSON on standard output.
        #[arg(long)]
        json: bool,
    },
    /// Explicitly wakes a configured WSL2 distribution.
    Start {
        /// WSL distribution name to start.
        distro: String,
    },
    /// Completes or retries WSL2-to-Windows pair-back for a configured distribution.
    PairBack {
        /// WSL distribution name to pair back from.
        distro: String,
        /// Remote name for this Windows server inside WSL2 (defaults to `windows`).
        #[arg(long = "windows-name", value_name = "REMOTE")]
        windows_name: Option<String>,
        /// Prints the pair-back result as JSON on standard output.
        #[arg(long)]
        json: bool,
    },
    /// Updates Shaman inside a configured WSL2 distribution.
    Update {
        /// WSL distribution name to update.
        distro: String,
        /// Proceeds without confirmation when the WSL2 server is running or has active sessions.
        #[arg(short = 'y', long)]
        yes: bool,
        /// Prints the update result as JSON on standard output.
        #[arg(long)]
        json: bool,
    },
    /// Non-destructively disconnects a configured WSL2 distribution on Windows.
    Remove {
        /// WSL distribution name to disconnect.
        distro: String,
    },
}

/// Arguments for `shaman wsl setup`.
#[derive(Args, Clone, Debug, Default)]
pub struct WslSetupArguments {
    /// Target WSL2 distribution (defaults to WSL's default `*` distribution).
    pub distro: Option<String>,
    /// Remote name on Windows for this WSL2 distribution.
    #[arg(long, value_name = "REMOTE")]
    pub name: Option<String>,
    /// Skips automatic WSL2-to-Windows pair-back after pairing Windows to WSL2.
    #[arg(long)]
    pub no_pair_back: bool,
    /// Remote name for this Windows server inside WSL2 (defaults to `windows`).
    #[arg(long = "windows-name", value_name = "REMOTE")]
    pub windows_name: Option<String>,
    /// Allows the target WSL2 distribution alone to keep a new identity key in software
    /// (`file` or `system`) if hardware is unavailable. Never applies to Windows's own identity.
    #[arg(long, value_enum, value_name = "TIER")]
    pub allow_software_identity: Option<SoftwareTier>,
    /// Explicit Linux binary path inside WSL2 or Windows path to a Linux ELF binary
    /// (for dev builds or non-release channels).
    #[arg(long, value_name = "PATH")]
    pub binary: Option<String>,
    /// Explicitly downloads and verifies a release (`<tag>` or `latest`) on dev builds or
    /// non-release channels.
    #[arg(long, value_name = "TAG|latest")]
    pub install_release: Option<String>,
    /// Appends `$HOME/.local/bin` to the distro's login shell profile if missing from login `PATH`.
    #[arg(long)]
    pub update_path: bool,
    /// Prints the setup result as JSON on standard output.
    #[arg(long)]
    pub json: bool,
}

impl WslSetupArguments {
    fn validate(&self) -> std::result::Result<(), &'static str> {
        if self.binary.is_some() && self.install_release.is_some() {
            return Err("--binary and --install-release cannot be used together");
        }
        Ok(())
    }
}

/// Runs `shaman wsl` for the current platform, exiting `1` immediately on
/// non-Windows hosts without touching any server.
pub async fn wsl(config: ManagedClientConfig, command: WslCommand) -> u8 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    #[cfg(not(windows))]
    {
        let _ = (config, command, &mut out);
        say(&mut err, UNSUPPORTED_PLATFORM_MESSAGE);
        FAILED
    }
    #[cfg(windows)]
    {
        wsl_with_io(config, command, &mut out, &mut err).await
    }
}

/// Runs `command` against the Channel's Server using the provided `out` and
/// `err` writers. Compiled unconditionally on all platforms so cross-platform
/// integration tests can exercise every subcommand against an in-process
/// fake-`WslHost` Server.
pub async fn wsl_with_io(
    config: ManagedClientConfig,
    command: WslCommand,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> u8 {
    match command {
        WslCommand::List { json } => {
            let Some(client) = reach_server(config, err).await else {
                return FAILED;
            };
            list(&client, json, out, err)
                .await
                .unwrap_or_else(|error| failed(&error, err))
        }
        WslCommand::Setup(arguments) => {
            if let Err(why) = arguments.validate() {
                say(err, &format!("error: {why}"));
                return BAD_COMMAND_LINE;
            }
            let Some(mut client) = connect_server_stream(config, err).await else {
                return FAILED;
            };
            setup(&mut client, &arguments, out, err)
                .await
                .unwrap_or_else(|error| failed(&error, err))
        }
        WslCommand::Status { distro, json } => {
            let Some(client) = reach_server(config, err).await else {
                return FAILED;
            };
            status(&client, distro.as_deref(), json, out, err)
                .await
                .unwrap_or_else(|error| failed(&error, err))
        }
        WslCommand::Start { distro } => {
            let Some(client) = reach_server(config, err).await else {
                return FAILED;
            };
            start(&client, &distro, out, err)
                .await
                .unwrap_or_else(|error| failed(&error, err))
        }
        WslCommand::PairBack {
            distro,
            windows_name,
            json,
        } => {
            let Some(client) = reach_server(config, err).await else {
                return FAILED;
            };
            pair_back(&client, &distro, windows_name, json, out, err)
                .await
                .unwrap_or_else(|error| failed(&error, err))
        }
        WslCommand::Update { distro, yes, json } => {
            let Some(mut client) = connect_server_stream(config, err).await else {
                return FAILED;
            };
            update(&mut client, &distro, yes, json, out, err)
                .await
                .unwrap_or_else(|error| failed(&error, err))
        }
        WslCommand::Remove { distro } => {
            let Some(client) = reach_server(config, err).await else {
                return FAILED;
            };
            remove(&client, &distro, out, err)
                .await
                .unwrap_or_else(|error| failed(&error, err))
        }
    }
}

/// Connects a `ManagedClient` with its live SSE event stream open, reporting
/// server startup to stderr only if a new server was launched.
async fn connect_server_stream(
    config: ManagedClientConfig,
    err: &mut dyn Write,
) -> Option<ManagedClient> {
    let channel = config.channel().to_owned();
    let started = AtomicBool::new(false);
    match ManagedClient::connect_reporting(config, |stage| {
        if stage == ConnectStage::Starting {
            started.store(true, Ordering::Relaxed);
        }
    })
    .await
    {
        Ok(client) => {
            if started.load(Ordering::Relaxed) {
                say(
                    err,
                    &format!("Started a Shaman server on the `{channel}` channel"),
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

fn write_stdout_line(out: &mut dyn Write, content: &str) -> Result<()> {
    writeln!(out, "{content}")?;
    out.flush()?;
    Ok(())
}

fn write_json(out: &mut dyn Write, value: &impl Serialize) -> Result<()> {
    let encoded = serde_json::to_string(value)?;
    write_stdout_line(out, &encoded)
}

// ---------------------------------------------------------------------------
// Subcommand implementations
// ---------------------------------------------------------------------------

async fn list(
    client: &ManagedClient,
    json: bool,
    out: &mut dyn Write,
    _err: &mut dyn Write,
) -> Result<u8> {
    let snapshot = client.administration().wsl_status(true).await?;
    if json {
        write_json(out, &snapshot)?;
        return Ok(SUCCESS);
    }
    write_stdout_line(out, &format_list(&snapshot))?;
    Ok(SUCCESS)
}

#[derive(Debug, Serialize)]
struct SingleDistroStatusJson<'a> {
    supported: bool,
    channel: &'a str,
    windows_version: &'a str,
    release_build: bool,
    host: &'a WslHostState,
    distro: &'a WslDistroSnapshot,
}

async fn status(
    client: &ManagedClient,
    distro: Option<&str>,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let snapshot = client.administration().wsl_status(true).await?;
    if let Some(name) = distro {
        let Some(entry) = snapshot.distro(name) else {
            say(
                err,
                &format!("Error: WSL distribution `{name}` was not found"),
            );
            return Ok(FAILED);
        };
        if json {
            write_json(
                out,
                &SingleDistroStatusJson {
                    supported: snapshot.supported,
                    channel: &snapshot.channel,
                    windows_version: &snapshot.windows_version,
                    release_build: snapshot.release_build,
                    host: &snapshot.host,
                    distro: entry,
                },
            )?;
            return Ok(SUCCESS);
        }
        write_stdout_line(out, &format_distro_status(&snapshot.host, entry))?;
        return Ok(SUCCESS);
    }

    if json {
        write_json(out, &snapshot)?;
        return Ok(SUCCESS);
    }
    write_stdout_line(out, &format_full_status(&snapshot))?;
    Ok(SUCCESS)
}

async fn start(
    client: &ManagedClient,
    distro: &str,
    out: &mut dyn Write,
    _err: &mut dyn Write,
) -> Result<u8> {
    let snapshot = client.administration().wsl_start_distro(distro).await?;
    let line = match snapshot
        .distro(distro)
        .and_then(|entry| entry.remote_name.as_deref())
    {
        Some(remote) => format!("Started WSL2 distribution `{distro}` (remote `{remote}`)."),
        None => format!("Started WSL2 distribution `{distro}`."),
    };
    write_stdout_line(out, &line)?;
    Ok(SUCCESS)
}

#[derive(Debug, Serialize)]
struct PrintedPairBack {
    distro: String,
    windows_remote_name: String,
    paired_back: bool,
}

async fn pair_back(
    client: &ManagedClient,
    distro: &str,
    windows_name: Option<String>,
    json: bool,
    out: &mut dyn Write,
    _err: &mut dyn Write,
) -> Result<u8> {
    let response: WslPairBackResponse = client
        .administration()
        .wsl_pair_back(
            distro,
            WslPairBackRequest {
                windows_remote_name: windows_name,
            },
        )
        .await?;
    if json {
        write_json(
            out,
            &PrintedPairBack {
                distro: response.distro,
                windows_remote_name: response.windows_remote_name,
                paired_back: true,
            },
        )?;
        return Ok(SUCCESS);
    }
    write_stdout_line(
        out,
        &format!(
            "Paired WSL2 distribution `{}` back to this Windows server as remote `{}`.",
            response.distro, response.windows_remote_name
        ),
    )?;
    Ok(SUCCESS)
}

async fn remove(
    client: &ManagedClient,
    distro: &str,
    out: &mut dyn Write,
    _err: &mut dyn Write,
) -> Result<u8> {
    let _snapshot = client.administration().wsl_remove_distro(distro).await?;
    write_stdout_line(
        out,
        &format!(
            "Disconnected WSL2 distribution `{distro}` from this Windows server. The Linux \
             binary, sessions, identity key, and data inside `{distro}` were left intact."
        ),
    )?;
    Ok(SUCCESS)
}

// ---------------------------------------------------------------------------
// `shaman wsl setup`
// ---------------------------------------------------------------------------

enum SetupStepAction {
    Continue,
    Finished(u8),
}

async fn setup(
    client: &mut ManagedClient,
    arguments: &WslSetupArguments,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let mut interrupt = Interrupt::listen();
    let admin = client.administration();

    // Intentionally leave `allow_wsl_software_identity: None` so the Server pauses
    // in `AwaitingIdentityConsent` only when the target WSL2 distro actually hits
    // a consent-requiring state. That lets this CLI:
    //   1. Print the canonical WSL risk warning to stderr ONLY when applied
    //      (clean zero-warning no-op on already-keyed, debug, or TPM distros),
    //   2. Enforce strict non-downgrade (`system` never silently becomes `file`),
    //   3. Reject Windows-host identity prompts separately with Windows's own
    //      `shaman server identity allow-software <tier>` remediation.
    let request = WslSetupRequest {
        distro: arguments.distro.clone(),
        remote_name: arguments.name.clone(),
        pair_back: !arguments.no_pair_back,
        windows_remote_name: arguments.windows_name.clone(),
        binary: arguments.binary.clone(),
        install_release: arguments.install_release.clone(),
        allow_wsl_software_identity: None,
        update_path: arguments.update_path,
        reset_broken_pairing: false,
    };

    let started = admin.wsl_start_setup(request).await?;
    let distro = started.distro;
    if arguments.distro.is_none() {
        say(err, &format!("Using default WSL distribution: {distro}"));
    }
    if started.attached {
        say(
            err,
            &format!("Attached to setup already in progress for `{distro}`"),
        );
    }

    let mut run = SetupRun {
        admin: &admin,
        distro: &distro,
        attached: started.attached,
        arguments,
        last_progress: String::new(),
        last_answered_prompt: None,
    };

    // Inspect the snapshot returned by `start_setup` immediately in case the job
    // already entered consent or finished before we listen on SSE.
    if let SetupStepAction::Finished(code) = run
        .handle_snapshot(&started.snapshot, true, out, err)
        .await?
    {
        return Ok(code);
    }

    loop {
        tokio::select! {
            () = interrupt.arrives() => {
                if run.attached {
                    say(
                        err,
                        &format!(
                            "Detached from WSL setup for `{distro}`; it remains in progress on \
                             the Windows server."
                        ),
                    );
                } else {
                    let _ = admin.wsl_cancel_setup(&distro).await;
                    say(err, &format!("Cancelled WSL setup for `{distro}`."));
                }
                return Ok(INTERRUPTED);
            }
            event = client.next() => {
                match event {
                    Some(ManagedEvent::WslStatus(snapshot)) => {
                        if let SetupStepAction::Finished(code) =
                            run.handle_snapshot(&snapshot, false, out, err).await?
                        {
                            return Ok(code);
                        }
                    }
                    Some(ManagedEvent::ServerShutdown(_)) | None => {
                        say(
                            err,
                            &format!(
                                "Error: the Windows server disconnected before WSL setup for \
                                 `{distro}` finished"
                            ),
                        );
                        return Ok(FAILED);
                    }
                    Some(_) => {}
                }
            }
        }
    }
}

struct SetupRun<'a> {
    admin: &'a crate::managed_client::Administration,
    distro: &'a str,
    attached: bool,
    arguments: &'a WslSetupArguments,
    last_progress: String,
    last_answered_prompt: Option<WslIdentityConsentPrompt>,
}

enum ConsentHandled {
    Approved(WslSnapshot),
    StoppedAndFailed,
}

impl SetupRun<'_> {
    async fn handle_snapshot(
        &mut self,
        snapshot: &WslSnapshot,
        authoritative: bool,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<SetupStepAction> {
        let mut current = snapshot.clone();
        let mut is_authoritative = authoritative;

        loop {
            let Some(entry) = current.distro(self.distro) else {
                if !is_authoritative {
                    current = self.admin.wsl_status(false).await?;
                    is_authoritative = true;
                    continue;
                }
                say(
                    err,
                    &format!(
                        "Error: WSL distribution `{}` disappeared during setup",
                        self.distro
                    ),
                );
                return Ok(SetupStepAction::Finished(FAILED));
            };

            match &entry.state {
                WslDistroState::SettingUp { phase } => {
                    report_setup_phase(self.distro, phase, &mut self.last_progress, err);
                    match phase {
                        WslSetupPhase::AwaitingIdentityConsent { prompt } => {
                            if self.last_answered_prompt.as_ref() == Some(prompt) {
                                // Wait for the job task to transition out of the exact prompt we
                                // already answered. A different prompt (e.g. a reactive
                                // `StoreRefusedFallback` or `WindowsHost` prompt) is handled at
                                // once without waiting for an intermediate phase event.
                                return Ok(SetupStepAction::Continue);
                            }
                            match self.handle_identity_consent(prompt, err).await? {
                                ConsentHandled::StoppedAndFailed => {
                                    return Ok(SetupStepAction::Finished(FAILED));
                                }
                                ConsentHandled::Approved(next_snapshot) => {
                                    self.last_answered_prompt = Some(prompt.clone());
                                    current = next_snapshot;
                                    is_authoritative = true;
                                    continue;
                                }
                            }
                        }
                        _ => {
                            self.last_answered_prompt = None;
                            return Ok(SetupStepAction::Continue);
                        }
                    }
                }
                _ => {
                    // An SSE event queued from pre-job `refresh_discovery()` can arrive after
                    // `start_setup` returns with a non-`SettingUp` state. Confirm against the
                    // Server's authoritative snapshot once before treating the job as finished.
                    if !is_authoritative {
                        current = self.admin.wsl_status(false).await?;
                        is_authoritative = true;
                        continue;
                    }
                    let code = finish_setup(self.distro, entry, self.arguments, out, err)?;
                    return Ok(SetupStepAction::Finished(code));
                }
            }
        }
    }

    async fn cancel_if_owned(&self, err: &mut dyn Write) {
        if self.attached {
            say(
                err,
                "Detached without cancelling the setup started by another client.",
            );
        } else {
            let _ = self.admin.wsl_cancel_setup(self.distro).await;
        }
    }

    async fn handle_identity_consent(
        &self,
        prompt: &WslIdentityConsentPrompt,
        err: &mut dyn Write,
    ) -> Result<ConsentHandled> {
        match prompt.target {
            WslIdentityConsentTarget::WindowsHost => {
                self.cancel_if_owned(err).await;
                say(
                    err,
                    &format!(
                        "Error: this Windows server cannot keep its identity key in hardware: {}",
                        prompt.cause
                    ),
                );
                if self.arguments.allow_software_identity.is_some() {
                    say(
                        err,
                        "Note: `--allow-software-identity` applies only to the target WSL2 \
                         distribution, never to this Windows server.",
                    );
                }
                if let Some(remediation) = prompt.remediation.as_deref().filter(|s| !s.is_empty()) {
                    say(err, remediation);
                }
                say(err, risk_for_tier(prompt.tier));
                say(
                    err,
                    &format!(
                        "To allow software fallback on this Windows server alone, run: `shaman \
                         server identity allow-software {}`",
                        prompt.tier
                    ),
                );
                Ok(ConsentHandled::StoppedAndFailed)
            }
            WslIdentityConsentTarget::WslDistro => {
                let Some(requested) = self.arguments.allow_software_identity else {
                    self.cancel_if_owned(err).await;
                    say(
                        err,
                        &format!(
                            "Error: WSL2 distribution `{}` cannot keep its server identity key \
                             in hardware: {}",
                            self.distro, prompt.cause
                        ),
                    );
                    if let Some(remediation) =
                        prompt.remediation.as_deref().filter(|s| !s.is_empty())
                    {
                        say(err, remediation);
                    }
                    say(err, wsl_risk_for_tier(prompt.tier));
                    say(
                        err,
                        &format!(
                            "To allow software fallback in `{}` and continue, re-run:\n  {}",
                            self.distro,
                            format_setup_rerun_command(self.distro, self.arguments, prompt.tier)
                        ),
                    );
                    return Ok(ConsentHandled::StoppedAndFailed);
                };

                let requested_tier: SoftwareFallbackTier = requested.into();
                if requested_tier == SoftwareFallbackTier::System
                    && (prompt.tier == SoftwareFallbackTier::File
                        || prompt.kind == WslIdentityConsentKind::StoreRefusedFallback)
                {
                    self.cancel_if_owned(err).await;
                    say(
                        err,
                        &format!(
                            "Error: the platform credential store is unavailable inside `{}`, \
                             and Shaman will not silently downgrade `--allow-software-identity \
                             system` to `file`.",
                            self.distro
                        ),
                    );
                    say(err, wsl_risk_for_tier(SoftwareFallbackTier::File));
                    say(
                        err,
                        &format!(
                            "To explicitly allow an owner-only file in `{}`, re-run:\n  {}",
                            self.distro,
                            format_setup_rerun_command(
                                self.distro,
                                self.arguments,
                                SoftwareFallbackTier::File
                            )
                        ),
                    );
                    return Ok(ConsentHandled::StoppedAndFailed);
                }

                say(
                    err,
                    &format!(
                        "Warning: allowing software identity (`{requested_tier}`) in `{}`: {}",
                        self.distro,
                        wsl_risk_for_tier(requested_tier)
                    ),
                );
                let snapshot = self
                    .admin
                    .wsl_submit_identity_consent(
                        self.distro,
                        WslIdentityConsentDecision {
                            target: WslIdentityConsentTarget::WslDistro,
                            allow_tier: Some(requested_tier),
                        },
                    )
                    .await?;
                Ok(ConsentHandled::Approved(snapshot))
            }
        }
    }
}

fn report_setup_phase(
    distro: &str,
    phase: &WslSetupPhase,
    last_progress: &mut String,
    err: &mut dyn Write,
) {
    let line = match phase {
        WslSetupPhase::Preflight => format!("Checking WSL2 environment in `{distro}`…"),
        WslSetupPhase::InstallingBinary {
            bytes_downloaded: Some(done),
            total_bytes: Some(total),
            detail,
        } if *total > 0 => {
            let pct = done.saturating_mul(100) / total;
            let suffix = detail
                .as_deref()
                .map(|d| format!(" ({d})"))
                .unwrap_or_default();
            format!("Installing Shaman in `{distro}`: {pct}%{suffix}")
        }
        WslSetupPhase::InstallingBinary { detail, .. } => match detail.as_deref() {
            Some(detail) => format!("Installing Shaman in `{distro}`: {detail}"),
            None => format!("Installing Shaman in `{distro}`…"),
        },
        WslSetupPhase::AwaitingIdentityConsent { .. } => return,
        WslSetupPhase::StartingServer => format!("Starting Shaman server in `{distro}`…"),
        WslSetupPhase::PairingToWsl => format!("Pairing Windows to `{distro}`…"),
        WslSetupPhase::PairingBack => format!("Pairing `{distro}` back to Windows…"),
    };
    if *last_progress != line {
        *last_progress = line.clone();
        say(err, &line);
    }
}

fn finish_setup(
    distro: &str,
    entry: &WslDistroSnapshot,
    arguments: &WslSetupArguments,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    match &entry.last_setup {
        Some(WslSetupOutcome::Completed { handoff }) => {
            if let Some(pair_back_error) = &handoff.pair_back_error {
                say(
                    err,
                    &format!(
                        "Warning: pair-back from `{distro}` to Windows failed: {pair_back_error}. \
                         Retry with `shaman wsl pair-back {}`.",
                        shell_quote_arg(distro)
                    ),
                );
            }
            if arguments.json {
                write_json(out, handoff)?;
            } else {
                write_stdout_line(out, &format_setup_handoff(handoff, arguments.no_pair_back))?;
            }
            Ok(SUCCESS)
        }
        Some(WslSetupOutcome::Failed {
            phase,
            message,
            manual_guidance,
            identity_problem,
        }) => {
            if let Some(problem) = identity_problem {
                print_setup_identity_problem(message, problem, err);
            } else {
                say(
                    err,
                    &format!("Error: WSL setup failed during {phase}: {message}"),
                );
            }
            if let Some(guidance) = manual_guidance {
                print_manual_guidance_to_err(guidance, message, err);
            }
            Ok(FAILED)
        }
        Some(WslSetupOutcome::Cancelled) => {
            say(err, &format!("WSL setup for `{distro}` was cancelled."));
            Ok(FAILED)
        }
        None => {
            say(
                err,
                &format!("Error: WSL setup for `{distro}` ended without an outcome"),
            );
            Ok(FAILED)
        }
    }
}

fn print_setup_identity_problem(message: &str, problem: &IdentityKeyProblem, err: &mut dyn Write) {
    let headline = if !problem.cause.is_empty() {
        &problem.cause
    } else {
        message
    };
    say(err, &format!("Error: {headline}"));
    if !problem.remediation.is_empty() && !headline.contains(problem.remediation.as_str()) {
        say(err, &problem.remediation);
    }
}

fn manual_guidance_lines(guidance: &ManualGuidance, already_said: Option<&str>) -> Vec<String> {
    let mut lines = Vec::new();
    if !guidance.message.is_empty()
        && already_said.is_none_or(|said| !said.contains(guidance.message.as_str()))
    {
        lines.push(guidance.message.clone());
    }
    if let Some(command) = &guidance.suggested_command
        && !guidance.message.contains(command.as_str())
    {
        lines.push(format!("Run: {command}"));
    }
    if let Some(url) = &guidance.release_url
        && !guidance.message.contains(url.as_str())
    {
        lines.push(format!("Release: {url}"));
    }
    lines
}

fn print_manual_guidance_to_err(
    guidance: &ManualGuidance,
    already_said: &str,
    err: &mut dyn Write,
) {
    for line in manual_guidance_lines(guidance, Some(already_said)) {
        say(err, &line);
    }
}

// ---------------------------------------------------------------------------
// `shaman wsl update`
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum CliWslUpdateOutcome {
    Updated {
        #[serde(skip_serializing_if = "Option::is_none")]
        from_version: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        to_version: Option<String>,
    },
    UpToDate {
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    ManualOnly {
        guidance: ManualGuidance,
    },
    Declined {
        message: String,
    },
    RolledBack {
        message: String,
    },
    Failed {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        manual_guidance: Option<ManualGuidance>,
    },
}

impl From<WslUpdateOutcome> for CliWslUpdateOutcome {
    fn from(outcome: WslUpdateOutcome) -> Self {
        match outcome {
            WslUpdateOutcome::Updated {
                from_version,
                to_version,
            } => Self::Updated {
                from_version,
                to_version,
            },
            WslUpdateOutcome::UpToDate { version } => Self::UpToDate { version },
            WslUpdateOutcome::ManualOnly { guidance } => Self::ManualOnly { guidance },
            WslUpdateOutcome::RolledBack { message } => Self::RolledBack { message },
            WslUpdateOutcome::Failed {
                message,
                manual_guidance,
            } => Self::Failed {
                message,
                manual_guidance,
            },
        }
    }
}

#[derive(Debug, Serialize)]
struct WslUpdateReport {
    distro: String,
    #[serde(flatten)]
    outcome: CliWslUpdateOutcome,
}

async fn update(
    client: &mut ManagedClient,
    distro: &str,
    yes: bool,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<u8> {
    let mut interrupt = Interrupt::listen();
    let admin = client.administration();

    // When `--yes` was omitted, refresh live non-waking discovery so we detect
    // any running WSL2 Server even if Windows's cached state was `Dormant` or
    // `ManuallyStopped` (without waking stopped distributions).
    let snapshot = admin.wsl_status(!yes).await?;
    let Some(entry) = snapshot.distro(distro) else {
        say(
            err,
            &format!("Error: WSL2 distribution `{distro}` is not configured"),
        );
        return Ok(FAILED);
    };
    if entry.remote_name.is_none() {
        say(
            err,
            &format!("Error: WSL2 distribution `{distro}` is not configured"),
        );
        return Ok(FAILED);
    }

    let running = matches!(entry.state, WslDistroState::PairedRunning);
    if !yes && running {
        let busy_sessions = match entry.remote_name.as_deref() {
            Some(remote_name) => count_busy_remote_sessions(client, remote_name).await,
            None => 0,
        };
        let message = match busy_sessions {
            0 => format!(
                "Updating restarts the running Shaman server in `{distro}`. Re-run with `shaman \
                 wsl update {} --yes` to proceed.",
                shell_quote_arg(distro)
            ),
            1 => format!(
                "Updating restarts the running Shaman server in `{distro}` and interrupts 1 \
                 active session. Re-run with `shaman wsl update {} --yes` to proceed.",
                shell_quote_arg(distro)
            ),
            n => format!(
                "Updating restarts the running Shaman server in `{distro}` and interrupts {n} \
                 active sessions. Re-run with `shaman wsl update {} --yes` to proceed.",
                shell_quote_arg(distro)
            ),
        };
        say(err, &format!("Error: {message}"));
        if json {
            write_json(
                out,
                &WslUpdateReport {
                    distro: distro.to_owned(),
                    outcome: CliWslUpdateOutcome::Declined { message },
                },
            )?;
        }
        return Ok(NOT_UPDATED);
    }

    say(err, &format!("Updating Shaman in `{distro}`…"));
    let mut last_progress = String::new();
    let updating = admin.wsl_update_distro(distro, WslUpdateRequest { yes });
    tokio::pin!(updating);

    let response = loop {
        tokio::select! {
            result = &mut updating => match result {
                Ok(response) => break response,
                Err(error) => {
                    if !yes
                        && let Some(refusal) = error.downcast_ref::<SessionError>()
                        && refusal.code == SessionErrorCode::ServingListenerFailed
                        && refusal.message.contains("--yes")
                    {
                        say(err, &format!("Error: {}", refusal.message));
                        if json {
                            write_json(
                                out,
                                &WslUpdateReport {
                                    distro: distro.to_owned(),
                                    outcome: CliWslUpdateOutcome::Declined {
                                        message: refusal.message.clone(),
                                    },
                                },
                            )?;
                        }
                        return Ok(NOT_UPDATED);
                    }
                    return Err(error);
                }
            },
            Some(event) = client.next() => {
                if let ManagedEvent::WslStatus(snap) = event
                    && let Some(row) = snap.distro(distro)
                    && let WslDistroState::Updating { phase, detail } = &row.state
                {
                    let line = match (phase.as_deref(), detail.as_deref()) {
                        (_, Some(detail)) => format!("Updating `{distro}`: {detail}"),
                        (Some(phase), None) => format!("Updating `{distro}`: {phase}"),
                        (None, None) => continue,
                    };
                    if last_progress != line {
                        last_progress = line.clone();
                        say(err, &line);
                    }
                }
            }
            () = interrupt.arrives() => {
                say(err, &format!("Interrupted while waiting for update in `{distro}`."));
                return Ok(INTERRUPTED);
            }
        }
    };

    let exit_code = match &response.outcome {
        WslUpdateOutcome::Updated { .. } | WslUpdateOutcome::UpToDate { .. } => SUCCESS,
        WslUpdateOutcome::ManualOnly { .. } => NOT_UPDATED,
        WslUpdateOutcome::RolledBack { .. } | WslUpdateOutcome::Failed { .. } => FAILED,
    };

    if json {
        if let WslUpdateOutcome::RolledBack { message } = &response.outcome {
            say(
                err,
                &format!("Error: update in `{distro}` was rolled back: {message}"),
            );
        } else if let WslUpdateOutcome::Failed { message, .. } = &response.outcome {
            say(
                err,
                &format!("Error: update in `{distro}` failed: {message}"),
            );
        } else if let WslUpdateOutcome::ManualOnly { .. } = &response.outcome {
            say(
                err,
                &format!("Error: Shaman cannot update `{distro}` automatically."),
            );
        }
        write_json(
            out,
            &WslUpdateReport {
                distro: response.distro,
                outcome: response.outcome.into(),
            },
        )?;
        return Ok(exit_code);
    }

    match &response.outcome {
        WslUpdateOutcome::Updated {
            from_version,
            to_version,
        } => {
            let line = match (from_version.as_deref(), to_version.as_deref()) {
                (Some(from), Some(to)) => {
                    format!("Updated Shaman in `{distro}` from v{from} to v{to}.")
                }
                (None, Some(to)) => format!("Updated Shaman in `{distro}` to v{to}."),
                _ => format!("Updated Shaman in `{distro}`."),
            };
            write_stdout_line(out, &line)?;
        }
        WslUpdateOutcome::UpToDate { version } => {
            let line = match version.as_deref() {
                Some(ver) => format!("Shaman in `{distro}` (v{ver}) is up to date."),
                None => format!("Shaman in `{distro}` is up to date."),
            };
            write_stdout_line(out, &line)?;
        }
        WslUpdateOutcome::ManualOnly { guidance } => {
            write_stdout_line(out, &format_manual_guidance(guidance))?;
            say(
                err,
                &format!("Error: Shaman cannot update `{distro}` automatically."),
            );
        }
        WslUpdateOutcome::RolledBack { message } => {
            say(
                err,
                &format!("Error: update in `{distro}` was rolled back: {message}"),
            );
        }
        WslUpdateOutcome::Failed {
            message,
            manual_guidance,
        } => {
            say(
                err,
                &format!("Error: update in `{distro}` failed: {message}"),
            );
            if let Some(guidance) = manual_guidance {
                print_manual_guidance_to_err(guidance, message, err);
            }
        }
    }

    Ok(exit_code)
}

async fn count_busy_remote_sessions(client: &ManagedClient, remote_name: &str) -> usize {
    let commands = client.session_commands_for(Outlook::Remote(remote_name.to_owned()));
    tokio::time::timeout(BUSY_SESSION_PROBE_TIMEOUT, commands.list_sessions(None))
        .await
        .ok()
        .and_then(Result::ok)
        .map(|sessions| {
            sessions
                .iter()
                .filter(|session| {
                    session.working_since().is_some() || session.monitoring_since().is_some()
                })
                .count()
        })
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Human-readable formatting helpers
// ---------------------------------------------------------------------------

fn host_lines(host: &WslHostState) -> Vec<String> {
    match host {
        WslHostState::Unsupported => vec!["WSL: unsupported on this host".to_owned()],
        WslHostState::NotInstalled { detail } => vec![
            format!("WSL: not installed ({detail})"),
            "Run `wsl --install` to install WSL2.".to_owned(),
        ],
        WslHostState::LegacyInboxWsl { detail } => vec![
            format!("WSL: legacy inbox WSL ({detail})"),
            "Run `wsl --update` to upgrade to Store/MSI WSL.".to_owned(),
        ],
        WslHostState::NoDistros { wsl_version } => {
            let head = match wsl_version.as_deref() {
                Some(version) => format!("WSL: ready (v{version}), no distributions installed"),
                None => "WSL: ready, no distributions installed".to_owned(),
            };
            vec![
                head,
                "Run `wsl --install -d Ubuntu` to install a WSL2 distribution.".to_owned(),
            ]
        }
        WslHostState::Ready { wsl_version } => match wsl_version.as_deref() {
            Some(version) => vec![format!("WSL: ready (v{version})")],
            None => vec!["WSL: ready".to_owned()],
        },
    }
}

fn distro_state_label(state: &WslDistroState) -> String {
    match state {
        WslDistroState::ReadyToSetup => "ready to set up".to_owned(),
        WslDistroState::SettingUp { phase } => match phase {
            WslSetupPhase::Preflight => "setting up (preflight)".to_owned(),
            WslSetupPhase::InstallingBinary { .. } => "setting up (installing binary)".to_owned(),
            WslSetupPhase::AwaitingIdentityConsent { .. } => {
                "setting up (awaiting identity consent)".to_owned()
            }
            WslSetupPhase::StartingServer => "setting up (starting server)".to_owned(),
            WslSetupPhase::PairingToWsl => "setting up (pairing to WSL)".to_owned(),
            WslSetupPhase::PairingBack => "setting up (pairing back)".to_owned(),
        },
        WslDistroState::PairedRunning => "paired, running".to_owned(),
        WslDistroState::PairedStopped { reason } => match reason {
            WslStoppedKind::Dormant => "paired, stopped (dormant)".to_owned(),
            WslStoppedKind::ExternallyStopped => "paired, stopped (externally stopped)".to_owned(),
            WslStoppedKind::ManuallyStopped => "paired, stopped (manually stopped)".to_owned(),
        },
        WslDistroState::Updating { phase, .. } => match phase.as_deref() {
            Some(phase) => format!("updating ({phase})"),
            None => "updating".to_owned(),
        },
        WslDistroState::Broken { reason } => match reason {
            WslBrokenReason::DistroMissing => "broken (distro missing)".to_owned(),
            WslBrokenReason::BinaryMissing { .. } => "broken (binary missing)".to_owned(),
            WslBrokenReason::KeyMismatch { .. } => "broken (key mismatch)".to_owned(),
            WslBrokenReason::Revoked { .. } => "broken (pairing revoked)".to_owned(),
        },
        WslDistroState::UnsupportedWsl1 => "unsupported (WSL1)".to_owned(),
    }
}

fn format_list(snapshot: &WslSnapshot) -> String {
    let mut lines = host_lines(&snapshot.host);
    for entry in &snapshot.distros {
        let mut row = format!(
            "  {}{}: WSL{}, {}",
            entry.name,
            if entry.is_default { " (default)" } else { "" },
            entry.wsl_version,
            distro_state_label(&entry.state)
        );
        if let Some(remote) = &entry.remote_name {
            row.push_str(&format!(" · remote `{remote}`"));
            if entry.paired_back {
                row.push_str(" · paired back");
            } else {
                row.push_str(" · one-way");
            }
        }
        if entry
            .update
            .as_ref()
            .is_some_and(|info| info.update_available)
        {
            row.push_str(" · update available");
        }
        lines.push(row);
    }
    lines.join("\n")
}

fn format_full_status(snapshot: &WslSnapshot) -> String {
    let mut sections = vec![host_lines(&snapshot.host).join("\n")];
    for entry in &snapshot.distros {
        sections.push(format_distro_details(entry));
    }
    sections.join("\n\n")
}

fn format_distro_status(host: &WslHostState, entry: &WslDistroSnapshot) -> String {
    format!(
        "{}\n\n{}",
        host_lines(host).join("\n"),
        format_distro_details(entry)
    )
}

fn format_distro_details(entry: &WslDistroSnapshot) -> String {
    let quoted = shell_quote_arg(&entry.name);
    let mut lines = vec![format!(
        "{}{} (WSL{})",
        entry.name,
        if entry.is_default { " (default)" } else { "" },
        entry.wsl_version
    )];
    lines.push(format!("  State: {}", distro_state_label(&entry.state)));
    if let Some(remote) = &entry.remote_name {
        lines.push(format!("  Remote: {remote}"));
        if entry.paired_back {
            lines.push("  Pair-back: active (WSL2 -> Windows)".to_owned());
        } else {
            lines.push(format!(
                "  Pair-back: not configured (run `shaman wsl pair-back {quoted}`)"
            ));
        }
    }
    if let Some(port) = entry.vsock_port {
        lines.push(format!("  Vsock port: 0x{port:08x}"));
    }
    if let Some(executable) = &entry.linux_executable {
        lines.push(format!("  Linux binary: {executable}"));
    }
    if let Some(update) = &entry.update {
        if update.update_available {
            let detail = match (
                update.installed_version.as_deref(),
                update.target_version.as_deref(),
            ) {
                (Some(cur), Some(target)) => format!("v{cur} -> v{target}"),
                (None, Some(target)) => format!("target v{target}"),
                (Some(cur), None) => format!("installed v{cur}"),
                (None, None) => "newer version available".to_owned(),
            };
            lines.push(format!(
                "  Update: available ({detail}); run `shaman wsl update {quoted}`"
            ));
        } else if let Some(installed) = update.installed_version.as_deref() {
            lines.push(format!("  Version: v{installed} (up to date)"));
        }
        if let Some(guidance) = &update.manual_guidance {
            lines.push(format!("  Update note: {}", guidance.message));
        }
    }
    // Actionable diagnostics per state.
    match &entry.state {
        WslDistroState::ReadyToSetup => {
            lines.push(format!("  Next: run `shaman wsl setup {quoted}`"));
        }
        WslDistroState::UnsupportedWsl1 => {
            lines.push(format!(
                "  Diagnostic: WSL1 is not supported; convert with `wsl --set-version {quoted} 2`"
            ));
        }
        WslDistroState::PairedStopped { reason } => {
            let hint = match reason {
                WslStoppedKind::Dormant => {
                    "wakes automatically on demand, or run `shaman wsl start`"
                }
                WslStoppedKind::ExternallyStopped => {
                    "stopped externally (e.g. `wsl --shutdown`); wakes on explicit use or `shaman \
                     wsl start`"
                }
                WslStoppedKind::ManuallyStopped => {
                    "stopped manually inside WSL2; run `shaman wsl start` to wake it"
                }
            };
            lines.push(format!(
                "  Diagnostic: {hint} (`shaman wsl start {quoted}`)"
            ));
        }
        WslDistroState::Broken { reason } => match reason {
            WslBrokenReason::DistroMissing => {
                lines.push(format!(
                    "  Diagnostic: distribution is missing from WSL; disconnect with `shaman wsl \
                     remove {quoted}`"
                ));
            }
            WslBrokenReason::BinaryMissing { executable, detail } => {
                lines.push(format!(
                    "  Diagnostic: recorded binary `{executable}` is missing ({detail}); run \
                     `shaman wsl remove {quoted}` and `shaman wsl setup {quoted}`"
                ));
            }
            WslBrokenReason::KeyMismatch { detail } => {
                lines.push(format!(
                    "  Diagnostic: server identity key mismatch ({detail}); run `shaman wsl \
                     remove {quoted}` and `shaman wsl setup {quoted}`"
                ));
            }
            WslBrokenReason::Revoked { detail } => {
                lines.push(format!(
                    "  Diagnostic: pairing was revoked ({detail}); run `shaman wsl remove \
                     {quoted}` and `shaman wsl setup {quoted}`"
                ));
            }
        },
        WslDistroState::PairedRunning
        | WslDistroState::SettingUp { .. }
        | WslDistroState::Updating { .. } => {}
    }
    lines.join("\n")
}

fn format_setup_handoff(handoff: &WslPostSetupHandoff, skipped_pair_back: bool) -> String {
    let quoted = shell_quote_arg(&handoff.distro);
    let mut lines = vec![format!(
        "WSL2 distribution `{}` is set up as remote `{}`.",
        handoff.distro, handoff.remote_name
    )];
    if handoff.paired_back {
        lines.push("Pair-back (WSL2 -> Windows) is active.".to_owned());
    } else if skipped_pair_back {
        lines.push(format!(
            "Pair-back was skipped. Run `shaman wsl pair-back {quoted}` later if you want WSL2 \
             sessions to reach Windows."
        ));
    } else if handoff.pair_back_error.is_some() {
        lines.push(format!(
            "Windows-to-WSL2 pairing is ready, but pair-back did not complete. Retry with `shaman \
             wsl pair-back {quoted}`."
        ));
    }

    if handoff.has_ready_provider {
        let ready = match handoff.enabled_available_providers {
            Some(1) => format!(
                "Ready: 1 provider is enabled and available in `{}`.",
                handoff.distro
            ),
            Some(count) => format!(
                "Ready: {count} providers are enabled and available in `{}`.",
                handoff.distro
            ),
            None => format!(
                "Ready: providers are enabled and available in `{}`.",
                handoff.distro
            ),
        };
        lines.push(ready);
        lines.push(format!(
            "Switch outlook to `{}` in Shaman, or open WSL2 with:\n  {}",
            handoff.remote_name, handoff.wsl_command
        ));
    } else {
        lines.push(format!(
            "Next: run Shaman inside `{}` to complete onboarding, enable providers, and configure \
             workspaces:\n  {}",
            handoff.distro, handoff.wsl_command
        ));
    }

    if !handoff.on_login_path {
        let bin_dir = linux_parent_dir(&handoff.linux_executable).unwrap_or("$HOME/.local/bin");
        lines.push(format!(
            "PATH note: `{bin_dir}` is not on `{}`'s login shell `PATH`. Add `export \
             PATH=\"{bin_dir}:$PATH\"` to your shell profile, or re-run `shaman wsl setup \
             {quoted} --update-path`.",
            handoff.distro
        ));
    }

    lines.join("\n")
}

/// Returns the POSIX parent directory of a Linux executable path (safe across
/// Windows, macOS, and Linux regardless of host path separator semantics).
fn linux_parent_dir(linux_executable: &str) -> Option<&str> {
    let trimmed = linux_executable.trim_end_matches('/');
    let (parent, _) = trimmed.rsplit_once('/')?;
    if parent.is_empty() {
        Some("/")
    } else {
        Some(parent)
    }
}

fn format_manual_guidance(guidance: &ManualGuidance) -> String {
    manual_guidance_lines(guidance, None).join("\n")
}

/// Builds the exact re-run command for `shaman wsl setup` with
/// `--allow-software-identity <tier>`, preserving every other flag the user supplied.
fn format_setup_rerun_command(
    distro: &str,
    arguments: &WslSetupArguments,
    tier: SoftwareFallbackTier,
) -> String {
    let mut parts = vec![
        "shaman".to_owned(),
        "wsl".to_owned(),
        "setup".to_owned(),
        shell_quote_arg(distro),
    ];
    if let Some(name) = &arguments.name {
        parts.push("--name".to_owned());
        parts.push(shell_quote_arg(name));
    }
    if arguments.no_pair_back {
        parts.push("--no-pair-back".to_owned());
    }
    if let Some(windows_name) = &arguments.windows_name {
        parts.push("--windows-name".to_owned());
        parts.push(shell_quote_arg(windows_name));
    }
    if let Some(binary) = &arguments.binary {
        parts.push("--binary".to_owned());
        parts.push(shell_quote_arg(binary));
    }
    if let Some(install_release) = &arguments.install_release {
        parts.push("--install-release".to_owned());
        parts.push(shell_quote_arg(install_release));
    }
    if arguments.update_path {
        parts.push("--update-path".to_owned());
    }
    if arguments.json {
        parts.push("--json".to_owned());
    }
    parts.push("--allow-software-identity".to_owned());
    parts.push(tier.to_string());
    parts.join(" ")
}

fn shell_quote_arg(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'\\')
        })
    {
        value.to_owned()
    } else {
        format!("\"{}\"", value.replace('\"', "\\\""))
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    #[command(name = "shaman")]
    struct TestCli {
        #[command(subcommand)]
        command: TestRoot,
    }

    #[derive(Debug, Subcommand)]
    enum TestRoot {
        #[cfg_attr(not(windows), command(hide = true))]
        Wsl {
            #[command(subcommand)]
            command: WslCommand,
        },
    }

    fn parse(args: &[&str]) -> std::result::Result<WslCommand, clap::Error> {
        let cli = TestCli::try_parse_from(args)?;
        let TestRoot::Wsl { command } = cli.command;
        Ok(command)
    }

    #[test]
    fn all_seven_wsl_subcommands_parse_and_validate_identically_across_platforms() {
        // 1. list [--json]
        assert!(matches!(
            parse(&["shaman", "wsl", "list"]).unwrap(),
            WslCommand::List { json: false }
        ));
        assert!(matches!(
            parse(&["shaman", "wsl", "list", "--json"]).unwrap(),
            WslCommand::List { json: true }
        ));

        // 2. setup [distro] [all flags]
        let setup_default = parse(&["shaman", "wsl", "setup"]).unwrap();
        match setup_default {
            WslCommand::Setup(args) => {
                assert_eq!(args.distro, None);
                assert!(!args.no_pair_back);
                assert!(!args.update_path);
                assert!(!args.json);
                assert!(args.validate().is_ok());
            }
            other => panic!("expected Setup, got {other:?}"),
        }

        let setup_full = parse(&[
            "shaman",
            "wsl",
            "setup",
            "Ubuntu-24.04",
            "--name",
            "ubuntu-dev",
            "--no-pair-back",
            "--windows-name",
            "win-host",
            "--allow-software-identity",
            "file",
            "--binary",
            "/home/alice/shaman",
            "--update-path",
            "--json",
        ])
        .unwrap();
        match setup_full {
            WslCommand::Setup(args) => {
                assert_eq!(args.distro.as_deref(), Some("Ubuntu-24.04"));
                assert_eq!(args.name.as_deref(), Some("ubuntu-dev"));
                assert!(args.no_pair_back);
                assert_eq!(args.windows_name.as_deref(), Some("win-host"));
                assert!(matches!(
                    args.allow_software_identity,
                    Some(SoftwareTier::File)
                ));
                assert_eq!(args.binary.as_deref(), Some("/home/alice/shaman"));
                assert!(args.update_path);
                assert!(args.json);
                assert!(args.validate().is_ok());
            }
            other => panic!("expected Setup, got {other:?}"),
        }

        let setup_release = parse(&[
            "shaman",
            "wsl",
            "setup",
            "--allow-software-identity",
            "system",
            "--install-release",
            "latest",
        ])
        .unwrap();
        match setup_release {
            WslCommand::Setup(args) => {
                assert!(matches!(
                    args.allow_software_identity,
                    Some(SoftwareTier::System)
                ));
                assert_eq!(args.install_release.as_deref(), Some("latest"));
                assert!(args.validate().is_ok());
            }
            other => panic!("expected Setup, got {other:?}"),
        }

        // Mutually exclusive --binary and --install-release
        let setup_conflict = parse(&[
            "shaman",
            "wsl",
            "setup",
            "--binary",
            "/tmp/shaman",
            "--install-release",
            "v0.5.0",
        ])
        .unwrap();
        match setup_conflict {
            WslCommand::Setup(args) => {
                assert!(args.validate().is_err());
            }
            other => panic!("expected Setup, got {other:?}"),
        }

        // Invalid software tier is rejected by clap
        assert!(
            parse(&[
                "shaman",
                "wsl",
                "setup",
                "--allow-software-identity",
                "bogus"
            ])
            .is_err()
        );

        // 3. status [distro] [--json]
        assert!(matches!(
            parse(&["shaman", "wsl", "status"]).unwrap(),
            WslCommand::Status {
                distro: None,
                json: false
            }
        ));
        match parse(&["shaman", "wsl", "status", "Debian", "--json"]).unwrap() {
            WslCommand::Status { distro, json } => {
                assert_eq!(distro.as_deref(), Some("Debian"));
                assert!(json);
            }
            other => panic!("expected Status, got {other:?}"),
        }

        // 4. start <distro>
        assert!(parse(&["shaman", "wsl", "start"]).is_err());
        match parse(&["shaman", "wsl", "start", "Ubuntu-24.04"]).unwrap() {
            WslCommand::Start { distro } => assert_eq!(distro, "Ubuntu-24.04"),
            other => panic!("expected Start, got {other:?}"),
        }

        // 5. pair-back <distro> [--windows-name <remote>] [--json]
        assert!(parse(&["shaman", "wsl", "pair-back"]).is_err());
        match parse(&[
            "shaman",
            "wsl",
            "pair-back",
            "Ubuntu-24.04",
            "--windows-name",
            "workstation",
            "--json",
        ])
        .unwrap()
        {
            WslCommand::PairBack {
                distro,
                windows_name,
                json,
            } => {
                assert_eq!(distro, "Ubuntu-24.04");
                assert_eq!(windows_name.as_deref(), Some("workstation"));
                assert!(json);
            }
            other => panic!("expected PairBack, got {other:?}"),
        }

        // 6. update <distro> [--yes] [--json]
        assert!(parse(&["shaman", "wsl", "update"]).is_err());
        match parse(&["shaman", "wsl", "update", "Ubuntu-24.04", "--yes", "--json"]).unwrap() {
            WslCommand::Update { distro, yes, json } => {
                assert_eq!(distro, "Ubuntu-24.04");
                assert!(yes);
                assert!(json);
            }
            other => panic!("expected Update, got {other:?}"),
        }

        // 7. remove <distro>
        assert!(parse(&["shaman", "wsl", "remove"]).is_err());
        match parse(&["shaman", "wsl", "remove", "Ubuntu-24.04"]).unwrap() {
            WslCommand::Remove { distro } => assert_eq!(distro, "Ubuntu-24.04"),
            other => panic!("expected Remove, got {other:?}"),
        }
    }

    #[test]
    fn rerun_command_preserves_original_flags_and_sets_target_tier() {
        let args = WslSetupArguments {
            distro: Some("Ubuntu-24.04".to_owned()),
            name: Some("dev box".to_owned()),
            no_pair_back: true,
            windows_name: Some("win".to_owned()),
            allow_software_identity: Some(SoftwareTier::System),
            binary: Some("/home/alice/shaman".to_owned()),
            install_release: None,
            update_path: true,
            json: true,
        };
        assert_eq!(
            format_setup_rerun_command("Ubuntu-24.04", &args, SoftwareFallbackTier::File),
            "shaman wsl setup Ubuntu-24.04 --name \"dev box\" --no-pair-back --windows-name win \
             --binary /home/alice/shaman --update-path --json --allow-software-identity file"
        );
    }

    #[test]
    fn post_setup_handoff_distinguishes_ready_providers_from_onboarding_and_path_hint() {
        let needs_onboarding = WslPostSetupHandoff {
            distro: "Ubuntu-24.04".to_owned(),
            remote_name: "Ubuntu-24.04".to_owned(),
            paired_back: true,
            pair_back_error: None,
            linux_executable: "/home/alice/.local/bin/shaman".to_owned(),
            on_login_path: false,
            wsl_command: "wsl -d Ubuntu-24.04 -- ~/.local/bin/shaman".to_owned(),
            enabled_available_providers: Some(0),
            has_ready_provider: false,
            provider_probe_error: None,
        };
        let text = format_setup_handoff(&needs_onboarding, false);
        assert!(text.contains("complete onboarding"), "{text}");
        assert!(
            text.contains("wsl -d Ubuntu-24.04 -- ~/.local/bin/shaman"),
            "{text}"
        );
        assert!(text.contains("/home/alice/.local/bin"), "{text}");
        assert!(text.contains("--update-path"), "{text}");

        // Non-release / dev-channel path uses that binary's parent directory, not hardcoded ~/.local/bin.
        let dev_handoff = WslPostSetupHandoff {
            linux_executable: "/home/alice/.local/share/shaman/dev/bin/shaman".to_owned(),
            wsl_command: "wsl -d Ubuntu-24.04 -- /home/alice/.local/share/shaman/dev/bin/shaman"
                .to_owned(),
            ..needs_onboarding.clone()
        };
        let dev_text = format_setup_handoff(&dev_handoff, false);
        assert!(
            dev_text.contains("/home/alice/.local/share/shaman/dev/bin"),
            "{dev_text}"
        );
        assert!(
            !dev_text.contains("$HOME/.local/bin"),
            "must not hardcode $HOME/.local/bin for channel-scoped installs: {dev_text}"
        );

        let ready = WslPostSetupHandoff {
            on_login_path: true,
            wsl_command: "wsl -d Ubuntu-24.04 -- shaman".to_owned(),
            enabled_available_providers: Some(2),
            has_ready_provider: true,
            ..needs_onboarding
        };
        let ready_text = format_setup_handoff(&ready, false);
        assert!(ready_text.contains("Ready: 2 providers"), "{ready_text}");
        assert!(ready_text.contains("Switch outlook"), "{ready_text}");
        assert!(!ready_text.contains("--update-path"), "{ready_text}");

        // linux_parent_dir edge cases
        assert_eq!(
            linux_parent_dir("/home/alice/.local/bin/shaman"),
            Some("/home/alice/.local/bin")
        );
        assert_eq!(linux_parent_dir("/shaman"), Some("/"));
        assert_eq!(linux_parent_dir("shaman"), None);
    }
}
