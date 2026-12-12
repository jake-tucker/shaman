//! How this machine's Server's updater stands, as every Client presents it
//! (ADR-0099): the [`UpdateSnapshot`] read from `GET /v1/update` and kept
//! fresh by the `update_status` event, the release notes read for the release
//! an update moves to, the rollback a Notice is claimed of, and an apply as a
//! Client watches it through, phase by phase, to the new Server or back.
//!
//! An update is only ever this machine's: whichever way the Outlook is
//! turned, the updater a Client speaks of is its own Server's, and the
//! Sessions an apply interrupts are those working here. Nothing an update
//! does raises a Notice save a rollback: an update available or ready is told
//! quietly, by the indicator a Client draws where it keeps its own status,
//! and nowhere at all once its reader snoozed that release.
//!
//! What a Client reads to say all this is here — which passive indicator
//! stands, what `/update` says of itself, which step an apply is at, the
//! words the confirmation says its scope and the work it interrupts in — and
//! so is what it asks of the Server for it, as [`UpdateAsk`]s, which the
//! shared runtime carries out and answers as [`UpdateAnswer`]s.

use std::collections::HashSet;

use shaman_protocol::{
    Outlook, SessionListItem,
    update::{
        ApplyJournal, ApplyPhase, InstallKind, ManualGuidance, ManualReason, ReleaseNotesResponse,
        ReleaseSummary, ReleaseTrack, RollbackNotice, UpdateEligibility, UpdateFailurePhase,
        UpdateSnapshot, UpdateState, VerificationSummary,
    },
};
use uuid::Uuid;

use crate::status::StatusRole;

#[cfg(test)]
mod tests;

/// What a Client says of an updater it has not heard from.
pub const NOT_CHECKED: &str = "Not checked yet";

/// What a build that never checks for updates says of itself.
pub const DEV_BUILD: &str =
    "This build is not an official release, so it never checks for updates.";

/// What a build run from somewhere that does not last says of itself.
pub const NON_LASTING: &str = "Shaman runs from a temporary location, so it never checks for updates. Install it to update it.";

/// What trying a failed update again does: downloads and stages the release again, or checks for one again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Retry {
    Download,
    Check,
}

/// What a Client may offer its reader to do of an update, as the updater stands; each Client words and lays out its
/// own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateOffer {
    /// Confirm and apply the staged update.
    Apply,
    /// Download and stage the release.
    Download,
    /// Copy the command that upgrades this install by hand.
    CopyCommand,
    /// Download and stage the release again, its last download having failed.
    RetryDownload,
    /// Check again, the last check having failed.
    RetryCheck,
    /// Snooze the release.
    Snooze,
    /// Check for a newer release now.
    Check,
    /// Copy the release's page on GitHub.
    CopyReleaseUrl,
    /// Leave the updater to what it is doing.
    Close,
}

/// How the updater stands, in a Client's words, and the tone a Client says them in: none where they are neutral.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateStatus {
    pub words: String,
    pub tone: Option<StatusRole>,
}

/// How often a Client watching an apply reads the helper's journal, which is
/// all there is to read while this machine's Server is down, by default.
pub const APPLY_JOURNAL_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// What a Client asks of this machine's Server's updater, or of the files its
/// apply helper keeps, for its runtime to carry out and answer with an
/// [`UpdateAnswer`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateAsk {
    /// `GET /v1/update`.
    Read,
    /// `POST /v1/update/check`.
    Check,
    /// `POST /v1/update/stage`.
    Stage,
    /// `POST /v1/update/snooze`, for the release named.
    Snooze(String),
    /// `GET /v1/update/release-notes`, for the release named.
    ReleaseNotes(String),
    /// `POST /v1/update/apply`.
    Apply,
    /// `POST /v1/update/rollback-notice/claim`, for the rollback named.
    ClaimRollback(Uuid),
    /// The Sessions with a working Turn on this machine's Server.
    ReadLocalWork,
    /// The apply helper's journal, and whether a helper runs, read now.
    ReadJournal,
    /// The same, read once the journal poll's interval has passed.
    PollJournal,
}

/// What an [`UpdateAsk`] came to.
#[derive(Clone, Debug)]
pub enum UpdateAnswer {
    /// How the updater stands, as `ask` answered it.
    Standing {
        ask: UpdateAsk,
        snapshot: Box<UpdateSnapshot>,
    },
    /// Why `ask` was refused or failed.
    Refused {
        ask: UpdateAsk,
        message: String,
    },
    ReleaseNotes {
        target: String,
        notes: Result<ReleaseNotesResponse, String>,
    },
    /// The apply asked for is under way.
    Applying,
    RollbackClaimed {
        notice: Uuid,
        claimed: bool,
    },
    /// The Titles of the Sessions working on this machine, none where they
    /// could not be read.
    LocalWork(Option<Vec<String>>),
    /// What the apply helper's journal said.
    Journal(Box<JournalReading>),
}

/// The apply helper's journal as read, and whether a helper runs: it holds
/// the apply lock for as long as it runs, so a journal with no helper is one
/// a helper that died left behind.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JournalReading {
    pub journal: Option<ApplyJournal>,
    pub helper_running: bool,
}

/// What an answer came to that its Client has to show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateHeard {
    Nothing,
    /// The Server gave this Client the Notice of this rollback, to raise.
    RolledBack(RollbackNotice),
    /// The apply this Client asked for was refused, for this reason.
    ApplyRefused(String),
    /// The helper's journal, read only once this machine's Server already
    /// answered as the build the apply moved to, says Shaman was updated
    /// under this Client, which hands over as on hearing it answer so.
    HandedOver(UpdateHandoff),
}

/// What this Client asked of the updater and awaits the answer to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pending {
    Checking,
    Staging,
    Snoozing,
}

/// What a Client tells its reader of an update, quietly, beside its own
/// status, where there is anything to tell and the reader has not snoozed it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateIndicator {
    /// Staged, verified and waiting to be applied.
    Ready {
        version: String,
    },
    /// Newer, not staged: one to download when asked.
    Available {
        version: String,
    },
    /// Newer, and to be installed by hand.
    ManualOnly {
        version: String,
    },
    Downloading {
        version: String,
        percent: u8,
    },
    Verifying {
        version: String,
    },
    /// What the reader asked of the updater failed.
    Failed,
}

/// A step of an apply as a Client shows it, in order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ApplyStep {
    Stopping,
    Snapshotting,
    Replacing,
    Starting,
    /// The new Server is ready: this Client hands over to it.
    Handoff,
}

impl ApplyStep {
    pub const ALL: [Self; 5] = [
        Self::Stopping,
        Self::Snapshotting,
        Self::Replacing,
        Self::Starting,
        Self::Handoff,
    ];

    /// The step a helper in `phase` stands at, where the phase says one.
    fn of(phase: ApplyPhase) -> Option<Self> {
        match phase {
            ApplyPhase::Preparing | ApplyPhase::Stopping => Some(Self::Stopping),
            ApplyPhase::Snapshotting => Some(Self::Snapshotting),
            ApplyPhase::Replacing => Some(Self::Replacing),
            ApplyPhase::Starting => Some(Self::Starting),
            ApplyPhase::Committing | ApplyPhase::Relaunching => Some(Self::Handoff),
            ApplyPhase::RollingBack | ApplyPhase::Unknown => None,
        }
    }
}

/// Who began an apply a Client watches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyOrigin {
    /// This Client asked for it.
    Asked,
    /// Another Client, or `shaman update`, did, and this one heard of it.
    Heard,
}

/// What a Client knows of the apply helper it watches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HelperSeen {
    /// No reading has found it running yet.
    NotYet,
    Running,
    /// It ran, and no longer does, with the Server not back: the Client stops
    /// standing the apply's overlay over its own recovery.
    Gone,
}

/// An apply this Client is watching, from its asking for it or hearing it
/// begin until this machine's Server answers again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplyProgress {
    pub target_version: String,
    /// The version being replaced, which a rollback restores.
    pub from_version: String,
    pub origin: ApplyOrigin,
    pub step: ApplyStep,
    /// Whether the helper is putting the old version back.
    pub rolling_back: bool,
    pub helper: HelperSeen,
    /// Whether the Server has said the apply is under way, or answered this
    /// Client's asking for it: until then a snapshot standing otherwise may
    /// be older than the asking, and ends nothing.
    confirmed: bool,
    /// What the apply replaces, as the updater, and then the helper's
    /// journal, says.
    pub install_kind: InstallKind,
    /// Whether this Client was handed over to the new build, which it is
    /// once alone.
    handed_over: bool,
}

impl ApplyProgress {
    /// Whether this Client asked for the apply.
    pub fn initiated(&self) -> bool {
        self.origin == ApplyOrigin::Asked
    }
}

/// What became of an apply as this machine's Server answered again, as
/// another build: Shaman was updated under this Client, which hands over to
/// the new one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UpdateHandoff {
    pub origin: ApplyOrigin,
    /// What the apply replaced: a desktop install's helper opens its desktop
    /// app again once it quits, and a bare install's opens none.
    pub install_kind: InstallKind,
}

impl UpdateHandoff {
    /// Whether the apply's helper opens the desktop app again once it quits:
    /// where it replaced a desktop install, whose app it is.
    pub fn reopens_desktop_app(&self) -> bool {
        self.install_kind == InstallKind::Desktop
    }

    /// Whether this Client asked for the update, so it is the one to start
    /// the new build in its place where it can.
    pub fn initiated(&self) -> bool {
        self.origin == ApplyOrigin::Asked
    }
}

/// The release notes held for the release an update moves to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReleaseNotesReading {
    Reading,
    Read(ReleaseNotesResponse),
    /// Why they could not be read: the release's page stands in for them.
    Failed(String),
}

/// The Sessions working on this machine, as read for a confirmation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum LocalWork {
    #[default]
    Unread,
    Reading,
    /// The Titles of the Sessions with a working Turn.
    Read(Vec<String>),
    /// They could not be read; the confirmation says nothing of them.
    Failed,
}

/// How this machine's Server's updater stands, as a Client holds it, and
/// what the Client asks of it.
#[derive(Clone, Debug, Default)]
pub struct UpdateStanding {
    snapshot: Option<UpdateSnapshot>,
    notes: Option<(String, ReleaseNotesReading)>,
    /// Every rollback whose Notice was asked of this Client to claim, so one
    /// pushed again is claimed no more.
    rollbacks_heard: HashSet<Uuid>,
    rollback_claims: Vec<Uuid>,
    /// The rollbacks heard and claimed, until the claim is answered.
    rollbacks_claiming: Vec<RollbackNotice>,
    /// The last rollback the Server gave this Client the Notice of, whose log
    /// stays to be found once the Notice is gone.
    rolled_back: Option<RollbackNotice>,
    apply: Option<ApplyProgress>,
    /// The build this machine's Server answered as last.
    local_build: Option<String>,
    /// Whether this machine's Server has answered as another build than it
    /// first did, which only an update under this Client makes it.
    build_changed: bool,
    /// The apply this Client let go of once handed over, by the versions it
    /// moved between, which a journal read since — its helper still running —
    /// never makes it watch again.
    let_go: Option<(String, String)>,
    local_work: LocalWork,
    /// Why the last thing this Client asked of the updater was refused.
    refusal: Option<String>,
    pending: Option<Pending>,
    asks: Vec<UpdateAsk>,
    /// Whether a reading of the apply helper's journal is under way, so one
    /// is under way at a time.
    reading_journal: bool,
    /// Whether the Server pushed how the updater stands since this Client
    /// last asked something of it. It pushes every change as it makes it, so
    /// what it pushed is no older than an answer, which then moves nothing.
    pushed_since_asked: bool,
}

impl UpdateStanding {
    /// The updater's standing as last heard, none before the first reading.
    pub fn snapshot(&self) -> Option<&UpdateSnapshot> {
        self.snapshot.as_ref()
    }

    /// Takes how the updater stands, read or pushed. A rollback it carries
    /// that this Client has not heard of is queued to be claimed; an apply it
    /// says is under way is watched; and one watched that it says is over —
    /// refused, or its helper never begun — is let go of.
    pub fn hear(&mut self, snapshot: UpdateSnapshot) {
        self.pushed_since_asked = true;
        self.take_snapshot(snapshot);
    }

    /// Queues the rollback `snapshot` carries to be claimed, where this Client
    /// has not heard of it: what an answer says of one stands, however old
    /// its state.
    fn take_rollback(&mut self, snapshot: &UpdateSnapshot) {
        if let Some(notice) = &snapshot.rollback_notice
            && self.rollbacks_heard.insert(notice.id)
        {
            self.rollback_claims.push(notice.id);
            self.rollbacks_claiming.push(notice.clone());
        }
    }

    fn take_snapshot(&mut self, snapshot: UpdateSnapshot) {
        self.take_rollback(&snapshot);
        match &snapshot.state {
            UpdateState::Applying { target_version } => {
                let begun = self.apply.is_none();
                let watched = self.apply.get_or_insert_with(|| ApplyProgress {
                    target_version: target_version.clone(),
                    from_version: snapshot.current_version.clone(),
                    origin: ApplyOrigin::Heard,
                    step: ApplyStep::Stopping,
                    rolling_back: false,
                    helper: HelperSeen::NotYet,
                    confirmed: true,
                    install_kind: snapshot.install_kind,
                    handed_over: false,
                });
                watched.confirmed = true;
                if begun {
                    self.read_journal();
                }
            }
            _ => {
                if self.apply.as_ref().is_some_and(|apply| apply.confirmed) {
                    self.apply = None;
                }
            }
        }
        // Notes read for one release say nothing of another.
        let target = snapshot
            .state
            .release()
            .map(|release| release.version.clone());
        if self
            .notes
            .as_ref()
            .is_some_and(|(held, _)| Some(held) != target.as_ref())
        {
            self.notes = None;
        }
        self.snapshot = Some(snapshot);
    }

    /// What this Client is to ask of the updater now, each once. A rollback's
    /// Notice is claimed only where `presentable`, so a Client that cannot
    /// show a Notice leaves it to one that can.
    pub fn take_asks(&mut self, presentable: bool) -> Vec<UpdateAsk> {
        let mut asks = std::mem::take(&mut self.asks);
        if presentable {
            asks.extend(
                std::mem::take(&mut self.rollback_claims)
                    .into_iter()
                    .map(UpdateAsk::ClaimRollback),
            );
        }
        asks
    }

    fn ask(&mut self, ask: UpdateAsk) {
        if !self.asks.contains(&ask) {
            self.asks.push(ask);
        }
    }

    /// Reads the helper's journal now, unless a reading is under way.
    fn read_journal(&mut self) {
        if !std::mem::replace(&mut self.reading_journal, true) {
            self.ask(UpdateAsk::ReadJournal);
        }
    }

    /// This machine's Server answered: how its updater stands is read afresh.
    pub fn server_answered(&mut self) {
        self.ask(UpdateAsk::Read);
    }

    /// This machine's Server went: where an update's helper stopped it, its
    /// journal says so, so a Client that never heard the apply begin watches
    /// it all the same.
    pub fn server_lost(&mut self) {
        self.read_journal();
    }

    /// The release an update would move to, where the updater knows of one.
    pub fn release(&self) -> Option<&ReleaseSummary> {
        self.snapshot.as_ref()?.state.release()
    }

    /// The manual guidance for an update this install must have installed by
    /// hand: one found so, or one whose apply macOS refused from where it was
    /// asked.
    pub fn manual_guidance(&self) -> Option<&ManualGuidance> {
        match &self.snapshot.as_ref()?.state {
            UpdateState::Available { manual_only, .. } => manual_only.as_ref(),
            UpdateState::Failed { manual, .. } => manual.as_ref(),
            _ => None,
        }
    }

    /// Whether the reader snoozed the release the updater stands at.
    pub fn is_snoozed(&self) -> bool {
        let Some(snapshot) = &self.snapshot else {
            return false;
        };
        snapshot.snoozed_version.as_ref().is_some_and(|snoozed| {
            self.release()
                .is_some_and(|release| &release.version == snoozed)
        })
    }

    /// Whether the build asks the network anything, where that is known.
    fn checks(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_none_or(|snapshot| snapshot.eligibility.checks())
    }

    /// Whether a check may be asked for: by a build that checks, while the
    /// updater is not already at work on one.
    pub fn can_check(&self) -> bool {
        self.checks()
            && self.pending.is_none()
            && !self.snapshot.as_ref().is_some_and(|snapshot| {
                matches!(
                    snapshot.state,
                    UpdateState::Checking
                        | UpdateState::Downloading { .. }
                        | UpdateState::Verifying { .. }
                        | UpdateState::Applying { .. }
                )
            })
    }

    /// Whether the release the updater stands at may be downloaded and staged: found and not staged, or its last
    /// download failed.
    pub fn can_stage(&self) -> bool {
        self.pending.is_none()
            && (matches!(
                self.snapshot.as_ref().map(|snapshot| &snapshot.state),
                Some(UpdateState::Available {
                    manual_only: None,
                    ..
                })
            ) || self.retry() == Some(Retry::Download))
    }

    /// What trying a failed update again does, where it failed: a download, verification or staging of a release
    /// this install stages is downloaded again, and anything else is checked for again.
    pub fn retry(&self) -> Option<Retry> {
        let snapshot = self.snapshot.as_ref()?;
        let UpdateState::Failed { phase, release, .. } = &snapshot.state else {
            return None;
        };
        let downloaded = matches!(
            phase,
            UpdateFailurePhase::Download
                | UpdateFailurePhase::Verify
                | UpdateFailurePhase::Extract
                | UpdateFailurePhase::SmokeCheck
                | UpdateFailurePhase::Stage
        );
        Some(
            if downloaded && release.is_some() && snapshot.eligibility.stages() {
                Retry::Download
            } else {
                Retry::Check
            },
        )
    }

    /// Tries a failed update again as [`Self::retry`] says, where it may be: answers whether it was asked.
    pub fn ask_retry(&mut self) -> bool {
        match self.retry() {
            Some(Retry::Download) => self.ask_stage(),
            Some(Retry::Check) => self.ask_check(),
            None => false,
        }
    }

    /// The release the updater stands at, where it is newer than the version running: the one an update moves to.
    pub fn newer_release(&self) -> Option<&ReleaseSummary> {
        let current = &self.snapshot.as_ref()?.current_version;
        self.release().filter(|release| &release.version != current)
    }

    /// What a build that never checks for updates says of itself, where this one never does.
    pub fn never_checks_words(&self) -> Option<&'static str> {
        match &self.snapshot.as_ref()?.eligibility {
            UpdateEligibility::DevBuild => Some(DEV_BUILD),
            UpdateEligibility::NonLastingPath => Some(NON_LASTING),
            _ => None,
        }
    }

    /// What may be done of the update as the updater stands, the primary first.
    pub fn offers(&self) -> Vec<UpdateOffer> {
        let Some(snapshot) = &self.snapshot else {
            return vec![UpdateOffer::Check];
        };
        if !snapshot.eligibility.checks() {
            return Vec::new();
        }
        let snooze = (!self.is_snoozed()).then_some(UpdateOffer::Snooze);
        let mut offered = Vec::new();
        match &snapshot.state {
            UpdateState::Ready { .. } => {
                offered.push(UpdateOffer::Apply);
                offered.extend(snooze);
                offered.extend([UpdateOffer::Check, UpdateOffer::CopyReleaseUrl]);
            }
            UpdateState::Available { manual_only, .. } => {
                match manual_only {
                    None => offered.push(UpdateOffer::Download),
                    Some(guidance) if guidance.suggested_command.is_some() => {
                        offered.push(UpdateOffer::CopyCommand);
                    }
                    Some(_) => {}
                }
                offered.extend(snooze);
                offered.extend([UpdateOffer::Check, UpdateOffer::CopyReleaseUrl]);
            }
            UpdateState::Failed {
                release, manual, ..
            } => {
                offered.push(match self.retry() {
                    Some(Retry::Download) => UpdateOffer::RetryDownload,
                    _ => UpdateOffer::RetryCheck,
                });
                if manual
                    .as_ref()
                    .is_some_and(|guidance| guidance.suggested_command.is_some())
                {
                    offered.push(UpdateOffer::CopyCommand);
                }
                if release.is_some() {
                    offered.push(UpdateOffer::CopyReleaseUrl);
                }
            }
            UpdateState::Idle { .. } | UpdateState::UpToDate { .. } => {
                offered.push(UpdateOffer::Check);
            }
            UpdateState::Checking
            | UpdateState::Downloading { .. }
            | UpdateState::Verifying { .. } => offered.push(UpdateOffer::Close),
            UpdateState::Applying { .. } => {}
        }
        offered
    }

    /// How the updater stands, as a Client says it beside the version running.
    pub fn status(&self) -> UpdateStatus {
        let said = |words: String, tone: Option<StatusRole>| UpdateStatus { words, tone };
        if self.pending == Some(Pending::Checking) {
            return said("Checking…".to_owned(), None);
        }
        let Some(snapshot) = &self.snapshot else {
            return said(NOT_CHECKED.to_owned(), None);
        };
        match &snapshot.eligibility {
            UpdateEligibility::DevBuild => return said("Development build".to_owned(), None),
            UpdateEligibility::NonLastingPath => {
                return said("Runs from a temporary location".to_owned(), None);
            }
            _ => {}
        }
        match &snapshot.state {
            UpdateState::Ready { release, .. } => said(
                format!("v{} ready to install", release.version),
                Some(StatusRole::Info),
            ),
            UpdateState::Available {
                release,
                manual_only: Some(_),
            } => said(
                format!("v{} · install it by hand", release.version),
                Some(StatusRole::Warning),
            ),
            UpdateState::Available { release, .. } => said(
                format!("v{} available", release.version),
                Some(StatusRole::Info),
            ),
            UpdateState::Downloading {
                release,
                bytes_downloaded,
                total_bytes,
            } => said(
                format!(
                    "Downloading v{} · {}%",
                    release.version,
                    download_percent(*bytes_downloaded, *total_bytes)
                ),
                Some(StatusRole::Info),
            ),
            UpdateState::Verifying { release } => said(
                format!("Verifying v{}…", release.version),
                Some(StatusRole::Info),
            ),
            UpdateState::Checking => said("Checking…".to_owned(), None),
            UpdateState::Applying { target_version } => said(
                format!("Updating to v{target_version}…"),
                Some(StatusRole::Info),
            ),
            UpdateState::Failed { phase, .. } => said(
                match phase {
                    UpdateFailurePhase::Check => "The last check failed",
                    UpdateFailurePhase::Apply => "The last update failed",
                    _ => "The last download failed",
                }
                .to_owned(),
                Some(StatusRole::Error),
            ),
            UpdateState::UpToDate { .. } => {
                said("Up to date".to_owned(), Some(StatusRole::Success))
            }
            UpdateState::Idle { .. } => said(NOT_CHECKED.to_owned(), None),
        }
    }

    /// Whether the release the updater stands at may be snoozed.
    pub fn can_snooze(&self) -> bool {
        self.pending.is_none()
            && !self.is_snoozed()
            && matches!(
                self.snapshot.as_ref().map(|snapshot| &snapshot.state),
                Some(UpdateState::Available { .. } | UpdateState::Ready { .. })
            )
    }

    /// Whether the staged update may be applied.
    pub fn can_apply(&self) -> bool {
        self.apply.is_none()
            && matches!(
                self.snapshot.as_ref().map(|snapshot| &snapshot.state),
                Some(UpdateState::Ready { .. })
            )
    }

    /// Asks for a check, where one may be: answers whether it was asked.
    pub fn ask_check(&mut self) -> bool {
        self.ask_pending(self.can_check(), Pending::Checking, UpdateAsk::Check)
    }

    /// Asks for the release to be staged, where it may be.
    pub fn ask_stage(&mut self) -> bool {
        self.ask_pending(self.can_stage(), Pending::Staging, UpdateAsk::Stage)
    }

    /// Asks for the release the updater stands at to be snoozed, where it may
    /// be.
    pub fn ask_snooze(&mut self) -> bool {
        let Some(version) = self.release().map(|release| release.version.clone()) else {
            return false;
        };
        self.ask_pending(
            self.can_snooze(),
            Pending::Snoozing,
            UpdateAsk::Snooze(version),
        )
    }

    fn ask_pending(&mut self, allowed: bool, pending: Pending, ask: UpdateAsk) -> bool {
        if allowed {
            self.refusal = None;
            self.pending = Some(pending);
            self.pushed_since_asked = false;
            self.ask(ask);
        }
        allowed
    }

    /// What this Client asked of the updater and awaits.
    pub fn pending(&self) -> Option<Pending> {
        self.pending
    }

    /// The passive indicator a Client draws beside its status: none while
    /// there is nothing to tell, the build asks nothing of the network, the
    /// reader snoozed the release, or a failure was the updater's own.
    pub fn indicator(&self) -> Option<UpdateIndicator> {
        let snapshot = self.snapshot.as_ref()?;
        if !snapshot.eligibility.checks() || self.is_snoozed() {
            return None;
        }
        Some(match &snapshot.state {
            UpdateState::Ready { release, .. } => UpdateIndicator::Ready {
                version: release.version.clone(),
            },
            UpdateState::Available {
                release,
                manual_only: None,
            } => UpdateIndicator::Available {
                version: release.version.clone(),
            },
            UpdateState::Available {
                release,
                manual_only: Some(_),
            } => UpdateIndicator::ManualOnly {
                version: release.version.clone(),
            },
            UpdateState::Downloading {
                release,
                bytes_downloaded,
                total_bytes,
            } => UpdateIndicator::Downloading {
                version: release.version.clone(),
                percent: download_percent(*bytes_downloaded, *total_bytes),
            },
            UpdateState::Verifying { release } => UpdateIndicator::Verifying {
                version: release.version.clone(),
            },
            UpdateState::Failed {
                user_initiated: true,
                ..
            } => UpdateIndicator::Failed,
            UpdateState::Failed { .. }
            | UpdateState::Idle { .. }
            | UpdateState::Checking
            | UpdateState::UpToDate { .. }
            | UpdateState::Applying { .. } => return None,
        })
    }

    /// What `/update` says of itself as the updater stands, where it has a
    /// release to name; its catalog description otherwise.
    pub fn command_description(&self) -> Option<String> {
        let snapshot = self.snapshot.as_ref()?;
        Some(match &snapshot.state {
            UpdateState::Ready { release, .. } => {
                format!("Review & install Shaman v{} (ready)", release.version)
            }
            UpdateState::Available {
                release,
                manual_only: Some(_),
            } => format!("Shaman v{} available (manual upgrade)", release.version),
            UpdateState::Available { release, .. } => {
                format!("Download & install Shaman v{}", release.version)
            }
            UpdateState::Downloading { release, .. } | UpdateState::Verifying { release } => {
                format!("View Shaman v{} download progress", release.version)
            }
            UpdateState::Failed {
                user_initiated: true,
                ..
            } => "Update failed · view details or retry".to_owned(),
            _ => return None,
        })
    }

    /// Whether anything of the updater is moving as it stands, for a Client
    /// that animates only what moves.
    pub fn animates(&self) -> bool {
        self.applying_overlay().is_some()
            || self.pending.is_some()
            || self.snapshot.as_ref().is_some_and(|snapshot| {
                matches!(
                    snapshot.state,
                    UpdateState::Checking
                        | UpdateState::Downloading { .. }
                        | UpdateState::Verifying { .. }
                )
            })
    }

    /// Asks for the notes of the release the updater stands at, where none
    /// are held or coming for it.
    pub fn want_release_notes(&mut self) {
        let Some(target) = self.release().map(|release| release.version.clone()) else {
            return;
        };
        if self.notes.as_ref().is_some_and(|(held, _)| *held == target) {
            return;
        }
        self.notes = Some((target.clone(), ReleaseNotesReading::Reading));
        self.ask(UpdateAsk::ReleaseNotes(target));
    }

    /// The release notes held for the release the updater stands at.
    pub fn release_notes(&self) -> Option<&ReleaseNotesReading> {
        let target = &self.release()?.version;
        self.notes
            .as_ref()
            .filter(|(held, _)| held == target)
            .map(|(_, reading)| reading)
    }

    /// Asks for the staged update to be applied, where it may be: this Client
    /// watches the apply from now, as the one that asked.
    pub fn ask_apply(&mut self) -> bool {
        if !self.can_apply() {
            return false;
        }
        let (Some(snapshot), Some(release)) = (&self.snapshot, self.release()) else {
            return false;
        };
        self.apply = Some(ApplyProgress {
            target_version: release.version.clone(),
            from_version: snapshot.current_version.clone(),
            origin: ApplyOrigin::Asked,
            step: ApplyStep::Stopping,
            rolling_back: false,
            helper: HelperSeen::NotYet,
            confirmed: false,
            install_kind: snapshot.install_kind,
            handed_over: false,
        });
        self.refusal = None;
        self.ask(UpdateAsk::Apply);
        self.read_journal();
        true
    }

    /// The apply this Client is watching, where it watches one.
    pub fn apply(&self) -> Option<&ApplyProgress> {
        self.apply.as_ref()
    }

    /// The apply whose overlay stands over the Client: one watched whose
    /// helper has not been seen to go.
    pub fn applying_overlay(&self) -> Option<&ApplyProgress> {
        self.apply
            .as_ref()
            .filter(|apply| apply.helper != HelperSeen::Gone)
    }

    /// Takes what an [`UpdateAsk`] came to, answering what the Client has to
    /// show of it.
    pub fn hear_answer(&mut self, answer: UpdateAnswer) -> UpdateHeard {
        match answer {
            UpdateAnswer::Standing { ask, snapshot } => {
                self.settle(&ask, None);
                // An answer carries how the updater stood as it was answered,
                // which a push since may have moved past: it never moves the
                // Client back.
                if self.pushed_since_asked {
                    self.take_rollback(&snapshot);
                } else {
                    self.take_snapshot(*snapshot);
                }
            }
            UpdateAnswer::Refused { ask, message } => match ask {
                UpdateAsk::Apply => {
                    if self.apply.as_ref().is_some_and(ApplyProgress::initiated) {
                        self.apply = None;
                    }
                    self.refusal = Some(message.clone());
                    return UpdateHeard::ApplyRefused(message);
                }
                UpdateAsk::Check | UpdateAsk::Stage | UpdateAsk::Snooze(_) => {
                    self.settle(&ask, Some(message));
                }
                // A reading that failed leaves what was held, which a
                // reconnect reads afresh.
                _ => {}
            },
            UpdateAnswer::ReleaseNotes { target, notes } => {
                if let Some((held, reading)) = &mut self.notes
                    && *held == target
                {
                    *reading = match notes {
                        Ok(notes) => ReleaseNotesReading::Read(notes),
                        Err(error) => ReleaseNotesReading::Failed(error),
                    };
                }
            }
            UpdateAnswer::Applying => {
                if let Some(apply) = &mut self.apply {
                    apply.confirmed = true;
                }
            }
            UpdateAnswer::RollbackClaimed { notice, claimed } => {
                let Some(position) = self
                    .rollbacks_claiming
                    .iter()
                    .position(|held| held.id == notice)
                else {
                    return UpdateHeard::Nothing;
                };
                let held = self.rollbacks_claiming.remove(position);
                if claimed {
                    self.rolled_back = Some(held.clone());
                    return UpdateHeard::RolledBack(held);
                }
            }
            UpdateAnswer::LocalWork(working) => {
                if self.local_work == LocalWork::Reading {
                    self.local_work = working.map_or(LocalWork::Failed, LocalWork::Read);
                }
            }
            UpdateAnswer::Journal(reading) => {
                if let Some(handoff) = self.hear_journal(*reading) {
                    return UpdateHeard::HandedOver(handoff);
                }
            }
        }
        UpdateHeard::Nothing
    }

    /// `ask` was answered, refused for `refusal` where it was.
    fn settle(&mut self, ask: &UpdateAsk, refusal: Option<String>) {
        let answered = match ask {
            UpdateAsk::Check => Some(Pending::Checking),
            UpdateAsk::Stage => Some(Pending::Staging),
            UpdateAsk::Snooze(_) => Some(Pending::Snoozing),
            _ => None,
        };
        if answered.is_some() && self.pending == answered {
            self.pending = None;
            self.refusal = refusal;
        }
    }

    /// Takes what the helper's journal says. An apply watched steps to the
    /// phase it names, and is polled on while its helper runs; one this
    /// Client never heard of, found under way, is watched from now; and a
    /// helper seen running and then gone with no Server back ends the
    /// overlay, so the Client's own recovery stands instead.
    ///
    /// This machine's Server may have answered as the apply's new build
    /// before the journal was read — its loss and its answering heard
    /// together, before the reading its loss asked for — when no apply was
    /// watched to hand over from. Read now, a journal naming that very build
    /// as its target hands over, as hearing the Server answer so would have:
    /// answered, where this Client saw its Server answer as another build
    /// first, so a Client started on the new build hands over to nothing.
    fn hear_journal(&mut self, reading: JournalReading) -> Option<UpdateHandoff> {
        self.reading_journal = false;
        let JournalReading {
            journal,
            helper_running,
        } = reading;
        if self.apply.is_none()
            && helper_running
            && let Some(journal) = &journal
            && self.let_go.as_ref()
                != Some(&(journal.from_version.clone(), journal.target_version.clone()))
        {
            self.apply = Some(ApplyProgress {
                target_version: journal.target_version.clone(),
                from_version: journal.from_version.clone(),
                origin: ApplyOrigin::Heard,
                step: ApplyStep::Stopping,
                rolling_back: false,
                helper: HelperSeen::NotYet,
                confirmed: true,
                install_kind: journal.install_kind,
                handed_over: false,
            });
        }
        let Some(apply) = &mut self.apply else {
            return None;
        };
        let mut handoff = None;
        if let Some(journal) = &journal
            && journal.target_version == apply.target_version
        {
            // The helper's own word for what it replaces, and so whether it opens the desktop app again.
            apply.install_kind = journal.install_kind;
            apply.rolling_back = journal.phase == ApplyPhase::RollingBack;
            if let Some(step) = ApplyStep::of(journal.phase) {
                apply.step = apply.step.max(step);
            }
            let landed = self.build_changed
                && journal.phase != ApplyPhase::RollingBack
                && journal.target_identity.is_some()
                && journal.target_identity == self.local_build;
            if landed && !apply.handed_over {
                apply.handed_over = true;
                apply.step = ApplyStep::Handoff;
                apply.rolling_back = false;
                handoff = Some(UpdateHandoff {
                    origin: apply.origin,
                    install_kind: apply.install_kind,
                });
            }
        }
        apply.helper = match (apply.helper, helper_running) {
            (_, true) => HelperSeen::Running,
            (HelperSeen::Running | HelperSeen::Gone, false) => HelperSeen::Gone,
            (HelperSeen::NotYet, false) => HelperSeen::NotYet,
        };
        if apply.helper != HelperSeen::Gone && !std::mem::replace(&mut self.reading_journal, true) {
            self.ask(UpdateAsk::PollJournal);
        }
        handoff
    }

    /// This machine's Server answered as `build`, `replaced` saying whether
    /// as another instance than last heard. Answering as another build than
    /// before while an apply is watched, Shaman was updated under this
    /// Client, which hands over; as the same build anew, the apply was rolled
    /// back, and is let go of. A Server of another build answering with no
    /// apply watched is no update of this Client's to hand over to.
    pub fn hear_connected(&mut self, build: &str, replaced: bool) -> Option<UpdateHandoff> {
        let previous = self.local_build.replace(build.to_owned());
        self.build_changed |= previous
            .as_deref()
            .is_some_and(|previous| previous != build);
        if let Some(apply) = &mut self.apply
            && previous
                .as_deref()
                .is_some_and(|previous| previous != build)
        {
            apply.step = ApplyStep::Handoff;
            apply.rolling_back = false;
            apply.handed_over = true;
            return Some(UpdateHandoff {
                origin: apply.origin,
                install_kind: apply.install_kind,
            });
        }
        if replaced {
            self.apply = None;
        }
        // The reading a reconnect brings stands in for anything heard of the
        // instance that went.
        self.local_work = LocalWork::Unread;
        self.server_answered();
        None
    }

    /// Where Shaman was updated under this Client, though its machine's
    /// Server speaks a wire it does not: the handoff, where an apply was
    /// watched, and none where nothing says an update was applied.
    pub fn updated_under(&self) -> Option<UpdateHandoff> {
        self.apply.as_ref().map(|apply| UpdateHandoff {
            origin: apply.origin,
            install_kind: apply.install_kind,
        })
    }

    /// Lets go of the apply watched, once Shaman was updated under a Client
    /// that stays open on the new build rather than hand over to it: for good,
    /// so a journal read since never brings it, or its handoff, back.
    pub fn let_go_of_apply(&mut self) {
        if let Some(apply) = self.apply.take() {
            self.let_go = Some((apply.from_version, apply.target_version));
        }
    }

    /// Why the last thing this Client asked of the updater was refused.
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    /// The last rollback this Client was given the Notice of, its log among
    /// it.
    pub fn rolled_back(&self) -> Option<&RollbackNotice> {
        self.rolled_back.as_ref()
    }

    /// The Sessions working on this machine, as last read.
    pub fn local_work(&self) -> &LocalWork {
        &self.local_work
    }

    /// Asks which Sessions are working on this machine, for a confirmation.
    pub fn read_local_work(&mut self) {
        self.local_work = LocalWork::Reading;
        self.ask(UpdateAsk::ReadLocalWork);
    }
}

/// `bytes` of `total` as a whole percentage, none of nothing.
pub fn download_percent(bytes: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    u8::try_from((u128::from(bytes.min(total)) * 100 / u128::from(total)).min(100)).unwrap_or(100)
}

/// What a Client calls the Release Track an install follows.
pub fn track_words(track: ReleaseTrack) -> &'static str {
    match track {
        ReleaseTrack::Stable => "stable track",
    }
}

/// What a Client says an apply is doing at `step`, moving to `target`: none
/// at the handoff, which each Client words as it hands over its own way.
pub fn apply_step_words(step: ApplyStep, target: &str) -> Option<String> {
    Some(match step {
        ApplyStep::Stopping => "Stopping local server…".to_owned(),
        ApplyStep::Snapshotting => "Snapshotting session database…".to_owned(),
        ApplyStep::Replacing => "Replacing installed binaries…".to_owned(),
        ApplyStep::Starting => format!("Starting v{target} and verifying /health…"),
        ApplyStep::Handoff => return None,
    })
}

/// What a Client says while an apply's helper puts `from` back, `target`
/// having failed to start.
pub fn rolling_back_words(from: &str, target: &str) -> String {
    format!("v{target} failed to start; restoring v{from}…")
}

/// What a Client says beside an apply under way of what happens should
/// `target` fail to start: `from` is put back.
pub fn rollback_reassurance(from: &str, target: &str) -> String {
    format!("If v{target} fails to start, Shaman restores v{from} and its session database.")
}

/// What a Client calls the kind of install an update replaces.
pub fn install_kind_words(kind: InstallKind) -> &'static str {
    match kind {
        InstallKind::Desktop => "Desktop app",
        InstallKind::Bare => "Bare shaman",
    }
}

/// Why an update is to be installed by hand, as a Client heads its guidance.
pub fn manual_reason_words(reason: ManualReason) -> &'static str {
    match reason {
        ManualReason::ExternallyManaged => "Upgrade with your package manager",
        ManualReason::NotWritable => "Install location is not writable",
        ManualReason::UpdaterTooOld => "Needs a newer installer",
        ManualReason::TargetMissing => "No build for this platform yet",
        ManualReason::AppManagementDenied => "Blocked by macOS",
    }
}

/// What a staged update was checked for before it was made ready, each with
/// whether it passed: its manifest's signature, its archive's digest, and its
/// code signature beside the smoke check where the platform checks one, the
/// smoke check alone otherwise.
pub fn verification_items(checks: &VerificationSummary) -> [(bool, &'static str); 3] {
    [
        (checks.manifest_signature, "Ed25519 manifest verified"),
        (checks.archive_digest, "SHA-256 archive digest"),
        match checks.code_signature {
            Some(signed) => (
                signed && checks.smoke_check,
                "Apple Developer ID + smoke test",
            ),
            None => (checks.smoke_check, "Pre-swap --version smoke test"),
        },
    ]
}

/// The Titles of the Sessions of `listing` with a working Turn, which an
/// apply on their machine interrupts.
pub fn working_titles(listing: Vec<SessionListItem>) -> Vec<String> {
    listing
        .into_iter()
        .filter_map(|item| match item {
            SessionListItem::Readable(summary) if summary.session.working_since.is_some() => {
                Some(summary.title)
            }
            _ => None,
        })
        .collect()
}

/// The words of a rollback's Notice.
pub fn rollback_notice_text(notice: &RollbackNotice) -> String {
    format!(
        "Update to v{} failed and was rolled back to v{}",
        notice.attempted_version, notice.restored_version
    )
}

/// What a confirmation says of where an apply reaches, the Outlook turned as
/// `outlook` is: this machine alone, and never a Remote's Sessions.
pub fn scope_sentence(outlook: &Outlook) -> String {
    match outlook.remote_name() {
        None => {
            "This updates and restarts Shaman on this machine. Every session is kept.".to_owned()
        }
        Some(remote) => format!(
            "This updates and restarts Shaman on this machine. Sessions on {} aren't affected.",
            shaman_text::shown_text::shown(remote, 40)
        ),
    }
}

/// What a confirmation says of the `count` Sessions working on this machine,
/// whose Turns an apply interrupts.
pub fn working_sentence(count: usize) -> String {
    match count {
        0 => "No sessions on this machine are working right now.".to_owned(),
        1 => "1 session on this machine has a working turn and will be interrupted.".to_owned(),
        count => {
            format!("{count} sessions on this machine have a working turn and will be interrupted.")
        }
    }
}

/// One item of a release's notes as a Client lists it: what changed, and the
/// kind of change its section says, where it stands under one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseNoteItem {
    /// `Added`, `Fixed`, or the section's own heading for any other kind.
    pub tag: Option<String>,
    pub text: String,
}

/// The items of a release's notes, read from their Markdown as `git-cliff`
/// writes it: a `###` heading names the kind of change for the bullets under
/// it, a heading of features reading as `Added` and one of fixes as `Fixed`;
/// a line of prose stands as an item of its own, under no kind.
pub fn release_note_items(markdown: &str) -> Vec<ReleaseNoteItem> {
    let mut tag: Option<String> = None;
    let mut items = Vec::new();
    for line in markdown.lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if let Some(heading) = line.strip_prefix('#') {
            let heading = heading.trim_start_matches('#').trim();
            let lowered = heading.to_lowercase();
            tag = Some(if lowered.contains("feat") || lowered.contains("add") {
                "Added".to_owned()
            } else if lowered.contains("fix") || lowered.contains("bug") {
                "Fixed".to_owned()
            } else {
                heading.to_owned()
            });
            continue;
        }
        match line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            Some(bullet) => items.push(ReleaseNoteItem {
                tag: tag.clone(),
                text: bullet.trim().to_owned(),
            }),
            None => items.push(ReleaseNoteItem {
                tag: None,
                text: line.to_owned(),
            }),
        }
    }
    items
}
