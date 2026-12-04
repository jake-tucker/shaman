//! `shaman update` (ADR-0099): checks for a newer release, says what it holds, and installs it, asking first where it
//! would restart what is running.
//!
//! Where a Server runs for the Channel this is a Client of its updater, reached through `/v1/update*` and its event
//! stream, reusing what it staged and failing fast on an apply already under way. Where none runs this runs the same
//! updater in its own process and starts no Server, so a Manual stop stays one, whatever `updates.mode` says: the
//! narrowing of ADR-0068 that ADR-0099 records.
//!
//! What was asked for goes to standard output, and only that: what was found, the release notes and what to do by
//! hand, or with `--json` the one object [`UpdateReport`] is. Progress, the question asked, warnings and errors go to
//! standard error, and nothing carries colour. How it exits is [`UPDATE_EXIT_STATUSES`].

mod attached;
mod standalone;

use std::{
    collections::HashMap,
    future::Future,
    io::{IsTerminal as _, Write},
    path::PathBuf,
};

use clap::Args;
use serde::Serialize;

use super::{BAD_COMMAND_LINE, FAILED, INTERRUPTED, Interrupt, SUCCESS, say};
use crate::{
    managed_client::{Attachment, ManagedClient, ManagedClientConfig},
    protocol::update::{
        InstallKind, ManualGuidance, ReleaseNotesResponse, ReleaseSummary, ReleaseTrack,
        UpdateEligibility, UpdateSnapshot, UpdateState,
    },
    updater::{UPDATE_LOG_FILE, UpdateStore},
};

/// The update cannot be installed by this command, or it was not let: see [`UPDATE_EXIT_STATUSES`].
pub const NOT_UPDATED: u8 = 3;

/// How `shaman update` exits and what each status means: the one source for its help.
pub const UPDATE_EXIT_STATUSES: [(u8, &str); 5] = [
    (
        SUCCESS,
        "It is up to date, the update was installed, or `--check` said what it found",
    ),
    (
        FAILED,
        "It failed, saying why on standard error: the network, a release that did not verify, an \
         update that was rolled back, or one already in progress",
    ),
    (BAD_COMMAND_LINE, "Its command line cannot be read"),
    (
        NOT_UPDATED,
        "It cannot update this install itself, and says what can: one a package manager keeps, \
         one it cannot write, a release it is too old to install or that has no build for this \
         machine, a build that is no official release or runs from where it does not last. Or \
         the update was declined, or it would restart what is running and could not ask: see \
         --yes",
    ),
    (INTERRUPTED, "It was interrupted by Ctrl+C"),
];

/// How `shaman update` exits, as its help says.
pub fn update_exit_status_help() -> String {
    let statuses = UPDATE_EXIT_STATUSES
        .iter()
        .map(|(status, meaning)| format!("  {status:<4} {meaning}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("Exit status:\n{statuses}")
}

#[derive(Args, Clone, Debug, Default)]
pub struct UpdateArguments {
    /// Checks for an update and says what it found, its release notes and whether it is downloaded, installing
    /// nothing.
    #[arg(long)]
    pub check: bool,
    /// Installs without asking where it would otherwise ask first: where a server or the desktop app is running, which
    /// the update restarts.
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Prints one JSON object on standard output saying what was found and done, and nothing else there.
    #[arg(long)]
    pub json: bool,
    /// Neither fetches nor prints the release notes.
    #[arg(long)]
    pub no_notes: bool,
}

/// Runs `shaman update` for the Channel `config` names, answering the status to exit with.
pub async fn update(config: ManagedClientConfig, arguments: UpdateArguments) -> u8 {
    let mut interrupt = Interrupt::listen();
    let mut err = std::io::stderr();
    let mut asking = Asking::of_this_process();
    // An apply this command runs alone holds the Channel's election as it swaps, which reads as a Server on its way up
    // or down; it is looked for first, and told as the updater standing alone tells it.
    let under_way = crate::updater::apply_under_way(UpdateStore::at(config.data_dir()).directory());
    let attachment = if under_way.is_some() {
        Ok(Attachment::NoneRunning)
    } else {
        match unless_interrupted(
            &mut interrupt,
            ManagedClient::attach_if_running(config.clone()),
        )
        .await
        {
            Some(attachment) => attachment,
            None => {
                let report = Report::new(&arguments, false).interrupted();
                return report.finish(&mut std::io::stdout(), &mut err);
            }
        }
    };
    let mut out = std::io::stdout();
    let report = match attachment {
        Ok(Attachment::Attached(client, health)) => {
            let mut updater = attached::Attached::new(config, *client, *health);
            run(
                &mut updater,
                &arguments,
                &mut asking,
                &mut interrupt,
                &mut out,
                &mut err,
            )
            .await
        }
        Ok(Attachment::NoneRunning) => {
            let mut updater = standalone::Standalone::new(config);
            run(
                &mut updater,
                &arguments,
                &mut asking,
                &mut interrupt,
                &mut out,
                &mut err,
            )
            .await
        }
        Ok(Attachment::NotReady(why)) => Report::unattached(
            &arguments,
            format!(
                "A Shaman server is running on the `{}` channel and is not ready: {why}. Try again \
                 once it is, or stop it with `shaman server stop`.",
                config.channel()
            ),
        ),
        Err(error) => Report::unattached(&arguments, format!("{error:#}")),
    };
    report.finish(&mut out, &mut err)
}

/// What `shaman update` asks of an updater: a running Server's, or with none running its own.
trait Updating {
    /// Whether this is a running Server's.
    fn server_attached(&self) -> bool;

    /// How the updater stands, having checked afresh where this install checks at all and no apply is under way. A
    /// check that failed stands as [`UpdateState::Failed`]; an error is the updater not being reached.
    async fn check(&mut self) -> Result<Checked, String>;

    /// The notes of the releases between the installed one and the one found.
    async fn release_notes(&mut self) -> Result<ReleaseNotesResponse, String>;

    /// How many sessions on this machine are working or monitoring, which restarting its server interrupts.
    async fn busy_sessions(&mut self) -> usize;

    /// Whether the desktop app of the install `snapshot` names is running.
    fn desktop_running(&self, snapshot: &UpdateSnapshot) -> bool {
        crate::updater::desktop_running(snapshot.install_kind, &snapshot.install_path)
    }

    /// Downloads, verifies and stages the release found, telling `progress` of each step, answering how the updater
    /// stands once it is ready; an error says why it is not.
    async fn stage(
        &mut self,
        progress: &mut (dyn FnMut(&UpdateState) + Send),
    ) -> Result<UpdateSnapshot, String>;

    /// Installs what is staged, answering once the update is committed or is not, or `interrupt` arrives where the
    /// update goes on without this command.
    async fn apply(&mut self, interrupt: &mut Interrupt) -> Applied;
}

/// What a check found: how the updater stands, and the apply already under way, where one is.
#[derive(Clone, Debug)]
struct Checked {
    snapshot: UpdateSnapshot,
    under_way: Option<UnderWay>,
}

impl Checked {
    /// How `snapshot` stands, an apply it shows under way among that.
    fn of(snapshot: UpdateSnapshot) -> Self {
        let under_way = match &snapshot.state {
            UpdateState::Applying { target_version } => Some(UnderWay {
                target_version: Some(target_version.clone()),
            }),
            _ => None,
        };
        Self {
            snapshot,
            under_way,
        }
    }
}

/// An apply already under way, to the version named where it is known.
#[derive(Clone, Debug, PartialEq, Eq)]
struct UnderWay {
    target_version: Option<String>,
}

impl UnderWay {
    fn said(&self) -> String {
        match &self.target_version {
            Some(target) => format!("An update to v{target} is already in progress."),
            None => "An update is already in progress.".to_owned(),
        }
    }
}

/// How applying came out.
#[derive(Debug, PartialEq, Eq)]
enum Applied {
    Updated,
    /// An apply was already under way.
    InProgress(UnderWay),
    Failed(String),
    /// It could not be installed from here, and must be by hand as the guidance says.
    Manual(ManualGuidance),
    /// The new version failed and the install was put back.
    RolledBack {
        reason: String,
        log: PathBuf,
    },
    Interrupted,
}

/// Where an apply on the Channel `config` names logs how it went.
fn update_log(config: &ManagedClientConfig) -> PathBuf {
    config.state_dir().join(UPDATE_LOG_FILE)
}

/// Whether, and how, this command may ask its reader to confirm.
enum Asking {
    /// On the terminal standard input and standard error both are.
    Terminal,
    /// Not at all: nobody is known to be there to answer.
    NotInteractive,
    /// With this answer, for a test.
    #[cfg(test)]
    Answer(&'static str),
}

impl Asking {
    fn of_this_process() -> Self {
        if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
            Self::Terminal
        } else {
            Self::NotInteractive
        }
    }

    fn interactive(&self) -> bool {
        !matches!(self, Self::NotInteractive)
    }

    /// The line answered, `None` where none could be read.
    async fn answer(&self) -> Option<String> {
        match self {
            // Read on a thread of its own rather than the runtime's blocking pool, whose shutdown would wait on a
            // read that Ctrl+C left unanswered.
            Self::Terminal => {
                let (answered, answer) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let read = std::io::stdin().read_line(&mut line).ok().map(|_| line);
                    let _ = answered.send(read);
                });
                answer.await.ok().flatten()
            }
            Self::NotInteractive => None,
            #[cfg(test)]
            Self::Answer(answer) => Some((*answer).to_owned()),
        }
    }
}

/// Whether `answer` says yes.
fn says_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// What was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Check,
    Apply,
}

/// What came of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    UpToDate,
    Available,
    /// An update was already being installed, as `--check` found it.
    Applying,
    Updated,
    ManualOnly,
    DevBuild,
    NonLastingPath,
    Declined,
    RolledBack,
    Failed,
}

/// What `shaman update --json` prints: the command line's own shape, declared here rather than borrowed from the
/// Server's protocol, so that nothing renamed on the Server's own API changes what a script reads (ADR-0068). What
/// could not be learned, the updater never having been reached, is `null`.
#[derive(Debug, Serialize)]
struct UpdateReport {
    action: Action,
    outcome: Outcome,
    current_version: Option<String>,
    target_version: Option<String>,
    track: Option<&'static str>,
    install_kind: Option<&'static str>,
    eligibility: Option<&'static str>,
    staged: bool,
    server_attached: bool,
    release_url: Option<String>,
    compare_url: Option<String>,
    notes: Vec<ReportedNote>,
    manual_guidance: Option<ReportedGuidance>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct ReportedNote {
    version: String,
    body: String,
}

#[derive(Debug, Serialize)]
struct ReportedGuidance {
    reason: &'static str,
    message: String,
    suggested_command: Option<String>,
    release_url: Option<String>,
}

/// What a run came to: what is reported of it, and what is printed for a reader on standard output.
struct Report {
    action: Action,
    outcome: Outcome,
    status: u8,
    snapshot: Option<UpdateSnapshot>,
    release: Option<ReleaseSummary>,
    under_way: Option<UnderWay>,
    staged: bool,
    server_attached: bool,
    notes: Option<ReleaseNotesResponse>,
    manual: Option<ManualGuidance>,
    error: Option<String>,
    /// What standard error says after the error, of it.
    afterword: Option<String>,
    /// Whether standard output carries the one JSON object rather than what a reader is told.
    json: bool,
    /// What standard output says, where it is not JSON, and has yet to be written there.
    said: Vec<String>,
}

impl Report {
    fn new(arguments: &UpdateArguments, server_attached: bool) -> Self {
        Self {
            action: if arguments.check {
                Action::Check
            } else {
                Action::Apply
            },
            outcome: Outcome::Failed,
            status: FAILED,
            snapshot: None,
            release: None,
            under_way: None,
            staged: false,
            server_attached,
            notes: None,
            manual: None,
            error: None,
            afterword: None,
            json: arguments.json,
            said: Vec::new(),
        }
    }

    /// A run failing for `message` without reaching an updater: a Server running but not ready, or not reached, was
    /// never attached to, so nothing was asked of its updater.
    fn unattached(arguments: &UpdateArguments, message: String) -> Self {
        Self::new(arguments, false).failing(Outcome::Failed, FAILED, message)
    }

    fn applying(&self) -> bool {
        self.action == Action::Apply
    }

    fn ends(mut self, outcome: Outcome, status: u8) -> Self {
        self.outcome = outcome;
        self.status = status;
        self
    }

    fn failing(mut self, outcome: Outcome, status: u8, message: String) -> Self {
        self.error = Some(message);
        self.ends(outcome, status)
    }

    /// Ends as `outcome`, which this command cannot install past: said and done for a check, and for an update, not
    /// updated, `message` saying why.
    fn cannot_install(self, outcome: Outcome, message: &str) -> Self {
        if self.applying() {
            self.failing(outcome, NOT_UPDATED, message.to_owned())
        } else {
            self.ends(outcome, SUCCESS)
        }
    }

    fn interrupted(self) -> Self {
        self.failing(Outcome::Failed, INTERRUPTED, "Interrupted.".to_owned())
    }

    /// Tells the reader `line` on standard output, once [`Report::emit`] or [`Report::finish`] writes it.
    fn say(&mut self, line: impl Into<String>) {
        self.said.push(line.into());
    }

    /// Writes on `out` what the reader was told and has yet to be shown, so it comes before what goes to standard
    /// error next — a warning, the question asked, progress — as it happened. With `--json` nothing is written until
    /// the one object [`Report::finish`] prints.
    fn emit(&mut self, out: &mut dyn Write) {
        if self.json || self.said.is_empty() {
            return;
        }
        let mut printed = self.said.join("\n");
        printed.push('\n');
        let _ = out.write_all(printed.as_bytes());
        let _ = out.flush();
        self.said.clear();
    }

    /// Where the changes from the installed release to the one found are compared, whatever the notes said.
    fn compare_url(&self) -> Option<String> {
        if let Some(notes) = &self.notes {
            return Some(notes.compare_url.clone());
        }
        let current = self.snapshot.as_ref()?.current_version.parse().ok()?;
        Some(crate::updater::compare_url(
            current,
            &self.release.as_ref()?.tag,
        ))
    }

    fn json(&self) -> UpdateReport {
        let snapshot = self.snapshot.as_ref();
        let notes = self.notes.as_ref();
        UpdateReport {
            action: self.action,
            outcome: self.outcome,
            current_version: snapshot.map(|snapshot| snapshot.current_version.clone()),
            target_version: self
                .release
                .as_ref()
                .map(|release| release.version.clone())
                .or_else(|| self.under_way.as_ref()?.target_version.clone()),
            track: snapshot.map(|snapshot| track_name(snapshot.track)),
            install_kind: snapshot.map(|snapshot| install_kind_name(snapshot.install_kind)),
            eligibility: snapshot.map(|snapshot| eligibility_name(&snapshot.eligibility)),
            staged: self.staged,
            server_attached: self.server_attached,
            release_url: notes
                .map(|notes| notes.release_url.clone())
                .or_else(|| Some(self.release.as_ref()?.release_url.clone())),
            compare_url: self.compare_url(),
            notes: notes
                .map(|notes| {
                    notes
                        .entries
                        .iter()
                        .map(|entry| ReportedNote {
                            version: entry.version.clone(),
                            body: entry.markdown.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            manual_guidance: self.manual.as_ref().map(|guidance| ReportedGuidance {
                reason: manual_reason_name(guidance),
                message: guidance.message.clone(),
                suggested_command: guidance.suggested_command.clone(),
                release_url: guidance.release_url.clone(),
            }),
            error: self.error.clone(),
        }
    }

    /// Prints what was asked for on `out` — the JSON object, or what a reader is told and has yet to be shown — and
    /// any error on `err`, answering the status to exit with.
    fn finish(mut self, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
        self.emit(out);
        if self.status != SUCCESS
            && let Some(error) = &self.error
        {
            say(err, &format!("Error: {error}"));
            if let Some(afterword) = &self.afterword {
                say(err, afterword);
            }
        }
        if self.json
            && let Ok(json) = serde_json::to_string(&self.json())
        {
            let _ = out.write_all(format!("{json}\n").as_bytes());
            let _ = out.flush();
        }
        self.status
    }
}

fn track_name(track: ReleaseTrack) -> &'static str {
    match track {
        ReleaseTrack::Stable => "stable",
    }
}

fn install_kind_name(kind: InstallKind) -> &'static str {
    match kind {
        InstallKind::Bare => "bare",
        InstallKind::Desktop => "desktop",
    }
}

fn eligibility_name(eligibility: &UpdateEligibility) -> &'static str {
    match eligibility {
        UpdateEligibility::Eligible => "eligible",
        UpdateEligibility::DevBuild => "dev_build",
        UpdateEligibility::NonLastingPath => "non_lasting_path",
        UpdateEligibility::ExternallyManaged { .. } => "externally_managed",
        UpdateEligibility::NotWritable { .. } => "not_writable",
    }
}

fn manual_reason_name(guidance: &ManualGuidance) -> &'static str {
    use crate::protocol::update::ManualReason;
    match guidance.reason {
        ManualReason::ExternallyManaged => "externally_managed",
        ManualReason::NotWritable => "not_writable",
        ManualReason::UpdaterTooOld => "updater_too_old",
        ManualReason::TargetMissing => "target_missing",
        ManualReason::AppManagementDenied => "app_management_denied",
    }
}

/// `work`, unless Ctrl+C arrives first.
async fn unless_interrupted<T>(
    interrupt: &mut Interrupt,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        done = work => Some(done),
        () = interrupt.arrives() => None,
    }
}

/// The most lines of release notes printed; the rest are a link away.
const NOTES_LINES: usize = 40;

/// The release notes as a reader is shown them, newest first, cut at [`NOTES_LINES`], and where to read them whole:
/// the release's page for one release, and the comparison of the two for more, or for notes that reach back no
/// further than the last releases.
fn notes_lines(notes: &ReleaseNotesResponse) -> Vec<String> {
    let mut lines = Vec::new();
    for entry in &notes.entries {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(format!("Shaman v{}", entry.version));
        lines.extend(entry.markdown.trim_end().lines().map(str::to_owned));
    }
    if lines.len() > NOTES_LINES {
        lines.truncate(NOTES_LINES);
        lines.push("…".to_owned());
    }
    let whole = if notes.entries.len() > 1 || notes.truncated {
        &notes.compare_url
    } else {
        &notes.release_url
    };
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.push(format!("Full release notes: {whole}"));
    lines
}

/// What manual guidance says, line by line.
fn guidance_lines(guidance: &ManualGuidance) -> Vec<String> {
    let mut lines = vec![guidance.message.clone()];
    if let Some(url) = &guidance.release_url
        && !guidance.message.contains(url.as_str())
    {
        lines.push(format!("Release: {url}"));
    }
    lines
}

/// What an update restarts, which its reader confirms first.
#[derive(Clone, Copy, Debug, Default)]
struct Restarting {
    /// The Channel's running Server.
    server: bool,
    /// The sessions on this machine working or monitoring, which restarting the Server interrupts.
    busy_sessions: usize,
    /// The install's desktop app.
    desktop: bool,
}

impl Restarting {
    fn anything(&self) -> bool {
        self.server || self.desktop
    }

    /// What restarts, as a refusal names it.
    fn named(&self) -> &'static str {
        match (self.server, self.desktop) {
            (true, true) => "the server and the desktop app",
            (true, false) => "the server",
            _ => "the desktop app",
        }
    }

    /// What a reader is told before confirming: what restarts, and what it interrupts.
    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.server {
            lines.push(
                "This updates and restarts the Shaman server on this machine. Every session is kept."
                    .to_owned(),
            );
            match self.busy_sessions {
                0 => {}
                1 => lines.push(
                    "1 session on this machine is working or monitoring and will be interrupted."
                        .to_owned(),
                ),
                n => lines.push(format!(
                    "{n} sessions on this machine are working or monitoring and will be \
                     interrupted."
                )),
            }
            lines.push("Open TUIs will exit.".to_owned());
        }
        if self.desktop {
            lines.push("The desktop app will close and open again.".to_owned());
        }
        lines
    }
}

/// Says how a download goes on standard error: at each further tenth, and once as it is verified.
struct ProgressSaid<'a> {
    err: &'a mut (dyn Write + Send),
    tenths: Option<u64>,
    verifying: bool,
}

impl ProgressSaid<'_> {
    fn tell(&mut self, state: &UpdateState) {
        match state {
            UpdateState::Downloading {
                release,
                bytes_downloaded,
                total_bytes,
            } if *total_bytes > 0 => {
                let tenths = bytes_downloaded.saturating_mul(10) / total_bytes;
                if self.tenths.is_none_or(|said| tenths > said) {
                    self.tenths = Some(tenths);
                    say(
                        self.err,
                        &format!("Downloading Shaman v{}: {}%", release.version, tenths * 10),
                    );
                }
            }
            UpdateState::Verifying { release } if !self.verifying => {
                self.verifying = true;
                say(self.err, &format!("Verifying Shaman v{}", release.version));
            }
            _ => {}
        }
    }
}

/// The graphical session a desktop app is opened again in, as this command's environment names it.
fn gui_env() -> HashMap<String, String> {
    [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ]
    .into_iter()
    .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
    .collect()
}

/// How asking to go on came out.
enum Confirmation {
    Go,
    /// It would restart what [`Restarting::named`] names, and nobody can be asked.
    NobodyToAsk(&'static str),
    Declined,
    Interrupted,
}

/// Asks, where installing `release` restarts what is running and `--yes` was not given, whether to go on: before
/// anything is downloaded, so declining costs nothing.
async fn confirm(
    updater: &mut impl Updating,
    snapshot: &UpdateSnapshot,
    release: &ReleaseSummary,
    arguments: &UpdateArguments,
    asking: &Asking,
    interrupt: &mut Interrupt,
    err: &mut (dyn Write + Send),
) -> Confirmation {
    let mut restarting = Restarting {
        server: updater.server_attached(),
        busy_sessions: 0,
        desktop: updater.desktop_running(snapshot),
    };
    if !restarting.anything() || arguments.yes {
        return Confirmation::Go;
    }
    if !asking.interactive() {
        return Confirmation::NobodyToAsk(restarting.named());
    }
    if restarting.server {
        match unless_interrupted(interrupt, updater.busy_sessions()).await {
            None => return Confirmation::Interrupted,
            Some(busy) => restarting.busy_sessions = busy,
        }
    }
    for line in restarting.lines() {
        say(err, &line);
    }
    let _ = write!(err, "Update Shaman to v{}? [y/N] ", release.version);
    let _ = err.flush();
    let answer = unless_interrupted(interrupt, asking.answer()).await;
    // The reader's own line ended the question, but for an answer that never came.
    if !matches!(answer, Some(Some(_))) {
        say(err, "");
    }
    match answer {
        None => Confirmation::Interrupted,
        Some(Some(answer)) if says_yes(&answer) => Confirmation::Go,
        Some(_) => {
            say(err, "Not updated.");
            Confirmation::Declined
        }
    }
}

/// `shaman update` against `updater`, as the module describes: what the reader is told goes to `out` as it is found,
/// ahead of what goes to `err` after it, and the rest once [`Report::finish`] is called.
async fn run(
    updater: &mut impl Updating,
    arguments: &UpdateArguments,
    asking: &mut Asking,
    interrupt: &mut Interrupt,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> Report {
    let mut report = Report::new(arguments, updater.server_attached());
    let checked = match unless_interrupted(interrupt, updater.check()).await {
        None => return report.interrupted(),
        Some(Err(message)) => return report.failing(Outcome::Failed, FAILED, message),
        Some(Ok(checked)) => checked,
    };
    let snapshot = checked.snapshot;
    report.snapshot = Some(snapshot.clone());
    let current = snapshot.current_version.clone();

    match &snapshot.eligibility {
        UpdateEligibility::DevBuild => {
            report.say(format!(
                "This build of Shaman (v{current}) is no official release, so it does not update \
                 itself."
            ));
            return report.cannot_install(
                Outcome::DevBuild,
                "Install an official release to update it with `shaman update`.",
            );
        }
        UpdateEligibility::NonLastingPath => {
            report.say(format!(
                "Shaman is running from {}, which does not last, so it does not update itself.",
                snapshot.install_path.display()
            ));
            return report.cannot_install(
                Outcome::NonLastingPath,
                "Install Shaman before updating it: move it out of the disk image or temporary \
                 folder it runs from.",
            );
        }
        _ => {}
    }

    if let Some(under_way) = checked.under_way {
        let said = under_way.said();
        report.under_way = Some(under_way);
        return if report.applying() {
            report.failing(Outcome::Failed, FAILED, said)
        } else {
            report.say(said);
            report.ends(Outcome::Applying, SUCCESS)
        };
    }

    let (release, manual) = match &snapshot.state {
        UpdateState::Failed { message, .. } => {
            return report.failing(
                Outcome::Failed,
                FAILED,
                format!("Could not check for an update: {message}"),
            );
        }
        UpdateState::UpToDate { .. } => {
            report.say(format!("Shaman v{current} is up to date."));
            return report.ends(Outcome::UpToDate, SUCCESS);
        }
        // A check that never ran or never finished, which says nothing of whether this is up to date.
        UpdateState::Idle { .. } | UpdateState::Checking | UpdateState::Applying { .. } => {
            return report.failing(
                Outcome::Failed,
                FAILED,
                "The check for an update did not finish; try again.".to_owned(),
            );
        }
        UpdateState::Available {
            release,
            manual_only,
        } => (release.clone(), manual_only.clone()),
        UpdateState::Downloading { release, .. }
        | UpdateState::Verifying { release }
        | UpdateState::Ready { release, .. } => (release.clone(), None),
    };
    report.staged = matches!(snapshot.state, UpdateState::Ready { .. });
    report.release = Some(release.clone());
    report.say(format!(
        "Shaman v{} is available; v{current} is installed.",
        release.version
    ));
    if report.staged {
        report.say("It is downloaded and verified, ready to install.");
    }

    report.emit(out);
    if !arguments.no_notes {
        match unless_interrupted(interrupt, updater.release_notes()).await {
            None => return report.interrupted(),
            Some(Ok(notes)) => {
                report.say("");
                for line in notes_lines(&notes) {
                    report.say(line);
                }
                report.notes = Some(notes);
            }
            Some(Err(message)) => {
                report.emit(out);
                say(
                    err,
                    &format!(
                        "Warning: the release notes could not be read: {message}. They are at {}",
                        release.release_url
                    ),
                )
            }
        }
    }

    if let Some(guidance) = manual {
        report.say("");
        for line in guidance_lines(&guidance) {
            report.say(line);
        }
        report.manual = Some(guidance);
        return report.cannot_install(
            Outcome::ManualOnly,
            "Shaman cannot install this update itself.",
        );
    }
    if arguments.check {
        report.say("");
        report.say("Run `shaman update` to install it.");
        return report.ends(Outcome::Available, SUCCESS);
    }

    // The summary and the notes are shown before anything is asked or downloaded.
    report.emit(out);
    match confirm(
        updater, &snapshot, &release, arguments, asking, interrupt, err,
    )
    .await
    {
        Confirmation::Go => {}
        Confirmation::NobodyToAsk(what) => {
            return report.failing(
                Outcome::Declined,
                NOT_UPDATED,
                format!(
                    "Updating restarts {what}, and there is no terminal to ask whether to. Run \
                     `shaman update --yes` to update without asking."
                ),
            );
        }
        Confirmation::Declined => return report.ends(Outcome::Declined, NOT_UPDATED),
        Confirmation::Interrupted => return report.interrupted(),
    }

    if !report.staged {
        let mut progress = ProgressSaid {
            err: &mut *err,
            tenths: None,
            verifying: false,
        };
        let staged =
            unless_interrupted(interrupt, updater.stage(&mut |state| progress.tell(state))).await;
        match staged {
            None => return report.interrupted(),
            Some(Err(message)) => {
                return report.failing(
                    Outcome::Failed,
                    FAILED,
                    format!("Could not download the update: {message}"),
                );
            }
            Some(Ok(staged)) => {
                report.staged = true;
                report.snapshot = Some(staged);
            }
        }
    }

    say(err, &format!("Installing Shaman v{}", release.version));
    match updater.apply(interrupt).await {
        Applied::Updated => {
            report.say("");
            report.say(format!("Shaman was updated to v{}.", release.version));
            report.ends(Outcome::Updated, SUCCESS)
        }
        Applied::InProgress(under_way) => {
            let said = under_way.said();
            report.under_way = Some(under_way);
            report.failing(Outcome::Failed, FAILED, said)
        }
        Applied::Failed(message) => report.failing(
            Outcome::Failed,
            FAILED,
            format!("The update failed: {message}"),
        ),
        Applied::Manual(guidance) => {
            report.say("");
            for line in guidance_lines(&guidance) {
                report.say(line);
            }
            report.manual = Some(guidance);
            report.failing(
                Outcome::ManualOnly,
                NOT_UPDATED,
                "Shaman cannot install this update itself.".to_owned(),
            )
        }
        Applied::RolledBack { reason, log } => {
            report.afterword = Some(format!("See the log: {}", log.display()));
            report.failing(
                Outcome::RolledBack,
                FAILED,
                format!(
                    "The update to v{} failed and was rolled back to v{current}: {reason}",
                    release.version
                ),
            )
        }
        Applied::Interrupted => {
            report.afterword = Some(
                "The update goes on without this command; `shaman update --check` says how it \
                 stands."
                    .to_owned(),
            );
            report.interrupted()
        }
    }
}

#[cfg(test)]
mod tests;
