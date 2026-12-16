//! `shaman server preview-browser`: preinstall and diagnose the server-owned
//! Chrome Headless Shell under Shaman's data directory.
//!
//! Operates directly against the channel's data directory without starting a
//! Shaman server so an operator can prepare a local or remote host before any
//! client connects. Requested output (and `--json`) goes to standard output;
//! progress and errors go to standard error.

use std::io::Write;

use clap::Subcommand;
use serde::Serialize;

use super::{FAILED, SUCCESS, say};
use crate::{
    managed_client::ManagedClientConfig,
    preview_browser::{
        DiagnosticReport, FALLBACK_NOTE, InstallError, InstallOptions, InstallProgress,
        PreviewBrowserManager,
    },
};

/// Preinstalls and diagnoses the server-owned Chrome Headless Shell used to
/// preview interactive HTML visuals.
#[derive(Debug, Subcommand)]
pub enum PreviewBrowserCommand {
    /// Downloads, verifies, and installs the pinned Chrome Headless Shell under
    /// Shaman's data directory, then runs sandboxed launch diagnostics.
    Install {
        /// Re-downloads and replaces an existing verified installation.
        #[arg(long)]
        force: bool,
        /// Prints one JSON object on standard output describing the install and diagnostics.
        #[arg(long)]
        json: bool,
    },
    /// Inspects host support, permissions, system dependencies, and runs a
    /// sandboxed launch smoke-check without downloading anything. This is the default.
    Diagnose {
        /// Prints one JSON object on standard output describing the diagnostic result.
        #[arg(long)]
        json: bool,
    },
}

/// JSON payload emitted by `shaman server preview-browser install --json`.
#[derive(Debug, Serialize)]
struct InstallJsonReport {
    action: &'static str,
    installed: bool,
    reused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remedies: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnostics: Option<DiagnosticReport>,
}

/// Runs `shaman server preview-browser` against `config`'s data directory,
/// answering the exit status.
pub async fn preview_browser(
    config: ManagedClientConfig,
    command: Option<PreviewBrowserCommand>,
) -> u8 {
    let manager = PreviewBrowserManager::new(config.data_dir());
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    preview_browser_with_io(&manager, command, &mut out, &mut err).await
}

/// Runs `command` (`diagnose` when omitted) against `manager`, writing
/// requested output to `out` and progress/errors to `err`.
pub async fn preview_browser_with_io(
    manager: &PreviewBrowserManager,
    command: Option<PreviewBrowserCommand>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let command = command.unwrap_or(PreviewBrowserCommand::Diagnose { json: false });
    match command {
        PreviewBrowserCommand::Install { force, json } => {
            run_install(manager, force, json, out, err).await
        }
        PreviewBrowserCommand::Diagnose { json } => run_diagnose(manager, json, out, err).await,
    }
}

async fn run_install(
    manager: &PreviewBrowserManager,
    force: bool,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let mut progress_printer = ProgressPrinter::new(err);
    let outcome = manager
        .install(InstallOptions { force }, |progress| {
            progress_printer.report(progress);
        })
        .await;

    match outcome {
        Ok(installed) => {
            let reused = installed.was_reused();
            let browser = installed.browser().clone();
            say(err, "Checking sandboxed launch...");
            let report = manager.diagnose().await;
            if json {
                let payload = InstallJsonReport {
                    action: "install",
                    installed: true,
                    reused,
                    error: None,
                    remedies: Vec::new(),
                    fallback_note: None,
                    diagnostics: Some(report.clone()),
                };
                if let Err(error) = write_json_line(out, &payload) {
                    say(err, &format!("Error: {error}"));
                    return FAILED;
                }
            } else {
                let verb = if reused {
                    "Reused verified"
                } else {
                    "Installed"
                };
                let _ = writeln!(
                    out,
                    "{verb} Chrome Headless Shell {} ({}) at {}\n",
                    browser.version,
                    browser.platform,
                    browser.executable_path.display()
                );
                let _ = write!(out, "{}", report.format_human());
            }
            if report.ready { SUCCESS } else { FAILED }
        }
        Err(error) => {
            let remedies = install_error_remedies(&error);
            if json {
                let payload = InstallJsonReport {
                    action: "install",
                    installed: false,
                    reused: false,
                    error: Some(error.to_string()),
                    remedies: remedies.clone(),
                    fallback_note: Some(FALLBACK_NOTE.to_owned()),
                    diagnostics: None,
                };
                let _ = write_json_line(out, &payload);
            }
            say(err, &format!("Error: {error}"));
            for remedy in &remedies {
                say(err, remedy);
            }
            say(err, FALLBACK_NOTE);
            FAILED
        }
    }
}

async fn run_diagnose(
    manager: &PreviewBrowserManager,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let report = manager.diagnose().await;
    if json {
        if let Err(error) = write_json_line(out, &report) {
            say(err, &format!("Error: {error}"));
            return FAILED;
        }
    } else {
        let _ = write!(out, "{}", report.format_human());
    }
    if report.ready { SUCCESS } else { FAILED }
}

fn write_json_line(out: &mut dyn Write, value: &impl Serialize) -> anyhow::Result<()> {
    let line = serde_json::to_string(value)?;
    writeln!(out, "{line}")?;
    Ok(())
}

fn install_error_remedies(error: &InstallError) -> Vec<String> {
    match error {
        InstallError::UnsupportedHost(_) => vec![
            "Run Shaman's server on Linux (x86_64/aarch64), macOS (aarch64/x86_64), or Windows (x86_64/aarch64)."
                .to_owned(),
        ],
        InstallError::Permissions { .. } => vec![
            "Ensure your user can write to Shaman's data directory (`SHAMAN_DATA_DIR`).".to_owned(),
        ],
        InstallError::Download(_) => vec![
            "Check network access to Chrome for Testing downloads and retry `shaman server preview-browser install`."
                .to_owned(),
        ],
        InstallError::Unpack(_) => vec![
            "The downloaded archive could not be unpacked safely. Retry `shaman server preview-browser install --force`."
                .to_owned(),
        ],
        InstallError::InvalidManifest(_) | InstallError::Io(_) => Vec::new(),
    }
}

/// Throttles download progress lines written to stderr so large transfers stay readable.
struct ProgressPrinter<'a> {
    err: &'a mut dyn Write,
    last_bucket: Option<u64>,
    saw_verifying: bool,
    saw_extracting: bool,
}

impl<'a> ProgressPrinter<'a> {
    fn new(err: &'a mut dyn Write) -> Self {
        Self {
            err,
            last_bucket: None,
            saw_verifying: false,
            saw_extracting: false,
        }
    }

    fn report(&mut self, progress: InstallProgress) {
        match progress {
            InstallProgress::Preparing => {}
            InstallProgress::Downloading {
                received_bytes,
                total_bytes,
            } => {
                if total_bytes == 0 {
                    return;
                }
                let percent = received_bytes.saturating_mul(100) / total_bytes;
                let bucket = if percent >= 100 {
                    100
                } else {
                    (percent / 10) * 10
                };
                if self.last_bucket != Some(bucket) {
                    self.last_bucket = Some(bucket);
                    say(
                        self.err,
                        &format!(
                            "Downloading Chrome Headless Shell: {bucket}% ({received_bytes}/{total_bytes} bytes)"
                        ),
                    );
                }
            }
            InstallProgress::Verifying => {
                if !self.saw_verifying {
                    self.saw_verifying = true;
                    say(self.err, "Verifying archive length and SHA-256...");
                }
            }
            InstallProgress::Extracting => {
                if !self.saw_extracting {
                    self.saw_extracting = true;
                    say(self.err, "Extracting Chrome Headless Shell...");
                }
            }
            InstallProgress::Complete => {}
        }
    }
}
