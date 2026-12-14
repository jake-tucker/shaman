//! How a Server's updater stands and what a Client may ask of it (ADR-0099).
//!
//! All of it is loopback alone: the routes beneath `/v1/update` and the
//! [`UPDATE_STATUS_EVENT`] on the Server's own event stream are refused to
//! Peers, never cross a Pairing, and are never offered to a Sidekick. So none
//! of these types is described to the Pairing wire's schema, and each may
//! change as freely as the rest of the loopback wire.

use std::{collections::HashMap, path::PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::SessionTimestamp;

/// The event on `GET /v1/events` carrying an [`UpdateSnapshot`] each time
/// the updater's standing changes. It is not sent as a stream opens: a
/// Client reads `GET /v1/update` for how the updater stands, and this keeps
/// it fresh.
pub const UPDATE_STATUS_EVENT: &str = "update_status";

/// Environment variable passed to a reopened macOS desktop app after an
/// update so the app replaces the apply-helper-started Server (named by its
/// `instance_id`) with one launched directly by the app bundle, keeping
/// macOS Local Network privacy attributed to the desktop app.
pub const RELAUNCH_REPLACE_SERVER_ENV: &str = "SHAMAN_RELAUNCH_REPLACE_SERVER";

/// The release cadence a build follows: only stable for now, a nightly track
/// left open for when nightly builds ship.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseTrack {
    #[default]
    Stable,
}

/// What an install of Shaman is: a bare `shaman`, or the desktop app with
/// the `shaman` it carries.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallKind {
    Bare,
    Desktop,
}

/// What manages an install that Shaman leaves to it to upgrade.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalManager {
    /// `cargo install`, into `~/.cargo/bin`.
    Cargo,
    Homebrew,
    Nix,
    Snap,
    Flatpak,
    Scoop,
    /// Winget, or anything else installing under `Program Files`.
    Winget,
    /// A distribution's own system prefix, such as `/usr/bin`.
    SystemPrefix,
}

/// Whether this install may update itself, and why not where it may not.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateEligibility {
    /// An official release build, installed where its user may write: it
    /// checks, stages and applies updates.
    Eligible,
    /// A build that is not an official release, or runs on another Channel:
    /// it follows no Release Track and asks nothing of the network.
    DevBuild,
    /// Run from somewhere that does not last, such as a mounted disk image or
    /// a temporary folder: it asks nothing of the network.
    NonLastingPath,
    /// Installed by a package manager, which upgrades it: it checks and
    /// informs, and stages nothing.
    ExternallyManaged { manager: ExternalManager },
    /// Installed where its user cannot write: it checks and informs, and
    /// stages nothing.
    NotWritable { directory: PathBuf },
}

impl UpdateEligibility {
    /// Whether a build so placed asks the network whether a release is newer.
    pub fn checks(&self) -> bool {
        !matches!(self, Self::DevBuild | Self::NonLastingPath)
    }

    /// Whether a build so placed may download, stage and apply an update.
    pub fn stages(&self) -> bool {
        matches!(self, Self::Eligible)
    }
}

/// A release an update would move to, as a Client presents it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReleaseSummary {
    pub version: String,
    pub tag: String,
    /// When the release was tagged; `None` where its manifest could not be read.
    pub published_at: Option<SessionTimestamp>,
    pub release_url: String,
}

/// What was checked of a staged update before it was called ready.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct VerificationSummary {
    /// The release's manifest carried a signature by a key this build trusts.
    pub manifest_signature: bool,
    /// The archive matched the size and SHA-256 its signed manifest gives.
    pub archive_digest: bool,
    /// The unpacked app or binary was signed by the release's Developer ID
    /// Team, on macOS; `None` where no such check is made.
    pub code_signature: Option<bool>,
    /// The unpacked `shaman` ran and named the release's version.
    pub smoke_check: bool,
}

/// Why an update a Client is told of must be installed by hand.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualReason {
    ExternallyManaged,
    NotWritable,
    /// The release needs a newer updater than this build's.
    UpdaterTooOld,
    /// The release carries no build of this install for this target.
    TargetMissing,
    /// macOS refused this process leave to modify the app bundle.
    AppManagementDenied,
}

/// What a Client tells its reader of an update it cannot install itself, as
/// the updater words it, so every Client says the same.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualGuidance {
    pub reason: ManualReason,
    pub message: String,
    pub suggested_command: Option<String>,
    pub release_url: Option<String>,
}

/// Which step of an update failed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateFailurePhase {
    Check,
    Download,
    Verify,
    Extract,
    SmokeCheck,
    Stage,
    Apply,
}

/// How the updater stands.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateState {
    Idle {
        last_checked_at: Option<SessionTimestamp>,
    },
    Checking,
    UpToDate {
        checked_at: SessionTimestamp,
    },
    /// A newer release, not staged: one to stage when asked, or, with
    /// `manual_only`, one its reader must install by hand.
    Available {
        release: ReleaseSummary,
        manual_only: Option<ManualGuidance>,
    },
    Downloading {
        release: ReleaseSummary,
        bytes_downloaded: u64,
        total_bytes: u64,
    },
    Verifying {
        release: ReleaseSummary,
    },
    /// Staged and verified, waiting to be applied.
    Ready {
        release: ReleaseSummary,
        staged_at: SessionTimestamp,
        checks: VerificationSummary,
    },
    Applying {
        target_version: String,
    },
    Failed {
        phase: UpdateFailurePhase,
        message: String,
        /// When the updater tries again of its own accord, where it will.
        retry_at: Option<SessionTimestamp>,
        release: Option<ReleaseSummary>,
        /// Whether a Client asked for what failed, so it is shown, rather
        /// than the updater working in the background, which a Client keeps
        /// quiet about.
        user_initiated: bool,
        /// How to install the release by hand, where what failed says this
        /// install cannot update itself from where it was asked: macOS's App
        /// Management refusing an update asked for from a terminal.
        #[serde(default)]
        manual: Option<ManualGuidance>,
    },
}

impl UpdateState {
    /// The release this state is about, where it is about one.
    pub fn release(&self) -> Option<&ReleaseSummary> {
        match self {
            Self::Available { release, .. }
            | Self::Downloading { release, .. }
            | Self::Verifying { release }
            | Self::Ready { release, .. } => Some(release),
            Self::Failed { release, .. } => release.as_ref(),
            Self::Idle { .. } | Self::Checking | Self::UpToDate { .. } | Self::Applying { .. } => {
                None
            }
        }
    }
}

/// An update that was rolled back, until one Client claims its Notice.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RollbackNotice {
    /// This rollback's own id, which a claim names.
    pub id: Uuid,
    pub attempted_version: String,
    pub restored_version: String,
    pub reason: String,
    pub log_path: PathBuf,
}

/// How a Server's updater stands, as every Client is told.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdateSnapshot {
    pub current_version: String,
    pub track: ReleaseTrack,
    pub install_kind: InstallKind,
    /// The installed binary, or the app bundle or directory, an update would
    /// replace.
    pub install_path: PathBuf,
    pub eligibility: UpdateEligibility,
    /// The release whose passive notice its reader put off, until a newer
    /// release or this one installed.
    pub snoozed_version: Option<String>,
    pub state: UpdateState,
    pub rollback_notice: Option<RollbackNotice>,
}

/// One release's notes, as a Client shows them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReleaseNoteEntry {
    pub version: String,
    pub tag: String,
    pub published_at: Option<SessionTimestamp>,
    pub markdown: String,
}

/// The notes of every release between the running one and the one an update
/// moves to, newest first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReleaseNotesResponse {
    pub entries: Vec<ReleaseNoteEntry>,
    pub release_url: String,
    /// A comparison of the two releases' sources, the fuller account where
    /// the notes stop short of the running release.
    pub compare_url: String,
    /// Whether releases between the two are missing from `entries`, the notes
    /// carrying only the most recent.
    pub truncated: bool,
}

/// Puts off the passive notice of the release `version`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SnoozeRequest {
    pub version: String,
}

/// Applies the staged update.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ApplyUpdateRequest {
    /// Whether the Client asking spawns the apply helper itself, as the
    /// desktop app does on macOS so the helper carries the app's signature.
    #[serde(default)]
    pub caller_spawn: bool,
    /// The graphical session's environment, for the helper to relaunch the
    /// desktop app into.
    #[serde(default)]
    pub gui_env: HashMap<String, String>,
}

/// The apply under way, and where its Client is to spawn the helper from
/// where it asked to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ApplyUpdateResponse {
    pub target_version: String,
    pub handoff_path: Option<PathBuf>,
    pub helper_exe: Option<PathBuf>,
}

/// The file, beneath `<data_dir>/updates/`, an apply helper keeps its
/// [`ApplyJournal`] in while it applies an update: written whole at each
/// phase, and removed once the update is committed or rolled back.
pub const APPLY_JOURNAL_FILE: &str = "apply-journal.json";

/// How long an apply's helper gives the desktop app to close of itself, once the update is committed, by default.
pub const DESKTOP_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long asking the macOS desktop app to quit, as its user would, may take to answer, by default.
pub const DESKTOP_QUIT_SCRIPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long an apply's helper gives the desktop app to close once asked, by default.
pub const DESKTOP_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The longest an apply's helper waits on the desktop app altogether, by default, before it leaves the app open and
/// opens no other: past it, an app still open says so itself.
pub const DESKTOP_WAIT: std::time::Duration = std::time::Duration::from_millis(
    DESKTOP_EXIT_WAIT.as_millis() as u64
        + DESKTOP_QUIT_SCRIPT_TIMEOUT.as_millis() as u64
        + DESKTOP_CLOSE_WAIT.as_millis() as u64,
);

/// The lock, beside the [`ApplyJournal`], an apply helper holds for as long
/// as it runs.
pub const APPLY_LOCK_FILE: &str = "apply.lock";

/// How far an apply helper has come, which a Client showing the apply reads,
/// and which tells a Server starting after a helper that never finished what
/// it left behind (ADR-0100).
///
/// The helper writing it runs the build being replaced, and the Clients and
/// Server reading it may already run the new one — the loopback wire is held
/// to no compatibility, but this file is read across that very update. So
/// every field added since is defaulted, and a phase this build does not know
/// reads as [`ApplyPhase::Unknown`], rather than the journal reading as none.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ApplyJournal {
    pub from_version: String,
    pub target_version: String,
    pub phase: ApplyPhase,
    pub install_kind: InstallKind,
    pub started_at: SessionTimestamp,
    /// Each file or bundle the update replaces, with where its replacement
    /// waits beside it and where the installed one is set aside.
    #[serde(default)]
    pub replacements: Vec<JournalReplacement>,
    /// The copy of the Session database taken before anything was replaced.
    #[serde(default)]
    pub db_backup_path: Option<PathBuf>,
    /// The build identity of the new version's `shaman`, which tells an app
    /// bundle of the new version from one of the old wherever either stands.
    #[serde(default)]
    pub target_identity: Option<String>,
    /// How far the new version's Server came, which says whether the Session
    /// database may still be put back.
    #[serde(default)]
    pub new_server: NewServer,
    /// Whether the Session database existed when the apply came to copy it:
    /// `Some(false)` tells a rollback to remove the one the new version made.
    /// `None` where the apply never looked, starting no Server.
    #[serde(default)]
    pub db_existed: Option<bool>,
    /// The rollback Notice a rollback records once it has put the old
    /// version back, written before it starts putting it back so a rollback
    /// a kill cuts short is still told of by the next start.
    #[serde(default)]
    pub rollback_notice: Option<RollbackNotice>,
}

impl ApplyJournal {
    /// Whether what this apply left resolves to the old version: where it
    /// never started the new one, or was rolling back from a new Server it
    /// ended unready, which served nothing. Otherwise the new version, which
    /// may have served, is kept.
    pub fn keeps_old_version(&self) -> bool {
        match self.phase {
            ApplyPhase::Preparing
            | ApplyPhase::Stopping
            | ApplyPhase::Snapshotting
            | ApplyPhase::Replacing => true,
            ApplyPhase::RollingBack => self.new_server == NewServer::EndedUnready,
            ApplyPhase::Starting
            | ApplyPhase::Committing
            | ApplyPhase::Relaunching
            | ApplyPhase::Unknown => false,
        }
    }
}

/// How far the new version's Server came in an apply.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NewServer {
    /// None was launched: the Session database is as the old version left it.
    #[default]
    NotStarted,
    /// One was launched, and may have served: the Session database is never
    /// put back from its copy.
    Started,
    /// One was launched, never seen ready, and ended by the helper holding
    /// the election, so it served nothing and its database may be put back.
    EndedUnready,
    /// A kind this build does not know, read as one that may have served.
    #[serde(other)]
    Unknown,
}

/// One file or bundle an apply replaces, as its journal names it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct JournalReplacement {
    /// What is installed, and replaced.
    pub installed: PathBuf,
    /// Where its replacement waits beside it before the swap.
    pub staged: PathBuf,
    /// Where what was installed is set aside by the swap, until the update is
    /// committed or rolled back.
    pub set_aside: PathBuf,
}

/// A phase of applying an update, in the order an apply goes through them.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyPhase {
    /// The update is being staged beside the install, with the running
    /// Server untouched.
    Preparing,
    /// The running Server is being stopped.
    Stopping,
    /// The Session database is being copied aside.
    Snapshotting,
    /// The installed binaries are being replaced.
    Replacing,
    /// The new Server is starting, and is waited on to be ready.
    Starting,
    /// The update is kept: what was set aside is being let go.
    Committing,
    /// The new Server is ready, and the desktop app is being closed and
    /// opened again on the new version.
    Relaunching,
    /// The new Server failed, and the old version is being put back.
    RollingBack,
    /// A phase this build does not know, from a helper of another build.
    #[serde(other)]
    Unknown,
}

/// Why the updater refused what a Client asked of it. Its routes are loopback alone, so it answers with this rather
/// than a Session error, whose codes cross the Pairing wire.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdateRefusal {
    pub code: UpdateRefusalCode,
    pub message: String,
}

impl std::fmt::Display for UpdateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UpdateRefusal {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateRefusalCode {
    /// The request was malformed, such as a snooze naming no newer version.
    InvalidRequest,
    /// This install, or how the updater stands, does not allow it: nothing to stage or apply, or an update this
    /// install must have installed by hand.
    NotApplicable,
    /// An update is already being applied.
    ApplyInProgress,
    /// Where releases are published did not give what was asked, or gave what failed its verification.
    ReleaseUnreadable,
    /// Shaman itself failed, writing or spawning what an apply needs.
    Internal,
    /// A code this build does not know, from a newer Server.
    #[serde(other)]
    Unknown,
}

/// A Client's claim to the Notice of the rollback `notice`, made as the
/// Client run `claimant`: one id for the whole of that run, so the Client
/// claiming again, not having heard it was given the Notice, is told it was.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RollbackNoticeClaimRequest {
    pub notice: Uuid,
    pub claimant: Uuid,
}

/// Whether the Client claiming a rollback's Notice was given it, to raise.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RollbackNoticeClaim {
    pub claimed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_is_spelled_as_clients_read_it() {
        let snapshot = UpdateSnapshot {
            current_version: "0.5.0".to_owned(),
            track: ReleaseTrack::Stable,
            install_kind: InstallKind::Desktop,
            install_path: PathBuf::from("Shaman.app"),
            eligibility: UpdateEligibility::ExternallyManaged {
                manager: ExternalManager::Homebrew,
            },
            snoozed_version: None,
            state: UpdateState::Downloading {
                release: ReleaseSummary {
                    version: "0.5.3".to_owned(),
                    tag: "v0.5.3".to_owned(),
                    published_at: Some(SessionTimestamp(1_796_396_400_000)),
                    release_url: "https://example.invalid".to_owned(),
                },
                bytes_downloaded: 1,
                total_bytes: 2,
            },
            rollback_notice: None,
        };
        let value = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(value["track"], "stable");
        assert_eq!(value["install_kind"], "desktop");
        assert_eq!(value["eligibility"]["kind"], "externally_managed");
        assert_eq!(value["eligibility"]["manager"], "homebrew");
        assert_eq!(value["state"]["state"], "downloading");
        assert_eq!(value["state"]["bytes_downloaded"], 1);
        let back: UpdateSnapshot = serde_json::from_value(value).unwrap();
        assert_eq!(back, snapshot);
    }

    #[test]
    fn an_apply_request_defaults_what_it_omits() {
        let request: ApplyUpdateRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(request, ApplyUpdateRequest::default());
    }
}
