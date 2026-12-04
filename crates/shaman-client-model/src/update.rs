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
//! what it asks of the Server for it the Client carries out itself, handing
//! each answer back.

use std::collections::HashSet;

use shaman_protocol::{
    Outlook,
    update::{
        ApplyJournal, ApplyPhase, ManualGuidance, ReleaseNotesResponse, ReleaseSummary,
        RollbackNotice, UpdateSnapshot, UpdateState,
    },
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// How often a Client watching an apply reads the helper's journal, which is
/// all there is to read while this machine's Server is down.
pub const APPLY_JOURNAL_POLL: std::time::Duration = std::time::Duration::from_millis(200);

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

/// An apply this Client is watching, from its asking for it or hearing it
/// begin until this machine's Server answers again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApplyProgress {
    pub target_version: String,
    /// The version being replaced, which a rollback restores.
    pub from_version: String,
    /// Whether this Client asked for the apply, rather than hearing of it.
    pub initiated: bool,
    pub step: ApplyStep,
    /// Whether the helper is putting the old version back.
    pub rolling_back: bool,
    /// Whether the Server has said the apply is under way, or answered this
    /// Client's asking for it: until then a snapshot standing otherwise may
    /// be older than the asking, and ends nothing.
    confirmed: bool,
}

/// What became of an apply as this machine's Server answered again, as
/// another build: Shaman was updated under this Client, which hands over to
/// the new one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateHandoff {
    /// Whether this Client asked for the apply, so it is the one to start
    /// the new build in its place where it can.
    pub initiated: bool,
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

/// How this machine's Server's updater stands, as a Client holds it.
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
    apply: Option<ApplyProgress>,
    /// The build this machine's Server answered as last.
    local_build: Option<String>,
    local_work: LocalWork,
    /// Why the last thing this Client asked of the updater was refused.
    refusal: Option<String>,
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
        if let Some(notice) = &snapshot.rollback_notice
            && self.rollbacks_heard.insert(notice.id)
        {
            self.rollback_claims.push(notice.id);
            self.rollbacks_claiming.push(notice.clone());
        }
        match &snapshot.state {
            UpdateState::Applying { target_version } => {
                let watched = self.apply.get_or_insert_with(|| ApplyProgress {
                    target_version: target_version.clone(),
                    from_version: snapshot.current_version.clone(),
                    initiated: false,
                    step: ApplyStep::Stopping,
                    rolling_back: false,
                    confirmed: true,
                });
                watched.confirmed = true;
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

    /// The release an update would move to, where the updater knows of one.
    pub fn release(&self) -> Option<&ReleaseSummary> {
        self.snapshot.as_ref()?.state.release()
    }

    /// The manual guidance for an update this install must have installed by
    /// hand.
    pub fn manual_guidance(&self) -> Option<&ManualGuidance> {
        match &self.snapshot.as_ref()?.state {
            UpdateState::Available { manual_only, .. } => manual_only.as_ref(),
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
                percent: percent(*bytes_downloaded, *total_bytes),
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
        self.apply.is_some()
            || self.snapshot.as_ref().is_some_and(|snapshot| {
                matches!(
                    snapshot.state,
                    UpdateState::Checking
                        | UpdateState::Downloading { .. }
                        | UpdateState::Verifying { .. }
                )
            })
    }

    /// The release whose notes are to be read now, marked as being read: the
    /// release the updater stands at, where none are held or coming for it.
    pub fn wanted_release_notes(&mut self) -> Option<String> {
        let target = self.release()?.version.clone();
        if self.notes.as_ref().is_some_and(|(held, _)| *held == target) {
            return None;
        }
        self.notes = Some((target.clone(), ReleaseNotesReading::Reading));
        Some(target)
    }

    /// Takes the release notes read for `target`, where they are still those
    /// wanted.
    pub fn hear_release_notes(
        &mut self,
        target: &str,
        notes: Result<ReleaseNotesResponse, String>,
    ) {
        if let Some((held, reading)) = &mut self.notes
            && held == target
        {
            *reading = match notes {
                Ok(notes) => ReleaseNotesReading::Read(notes),
                Err(error) => ReleaseNotesReading::Failed(error),
            };
        }
    }

    /// The release notes held for the release the updater stands at.
    pub fn release_notes(&self) -> Option<&ReleaseNotesReading> {
        let target = &self.release()?.version;
        self.notes
            .as_ref()
            .filter(|(held, _)| held == target)
            .map(|(_, reading)| reading)
    }

    /// The rollbacks whose Notice this Client is to claim of the Server now,
    /// each once.
    pub fn take_rollback_claims(&mut self) -> Vec<Uuid> {
        std::mem::take(&mut self.rollback_claims)
    }

    /// The Server answered this Client's claim to the Notice of the rollback
    /// `notice`: where it was given it, the Notice's words to raise.
    pub fn rollback_claimed(&mut self, notice: Uuid, claimed: bool) -> Option<String> {
        let position = self
            .rollbacks_claiming
            .iter()
            .position(|held| held.id == notice)?;
        let held = self.rollbacks_claiming.remove(position);
        claimed.then(|| rollback_notice_text(&held))
    }

    /// This Client asked for the staged update to be applied: it watches the
    /// apply from now, as the one that asked.
    pub fn apply_asked(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let Some(release) = snapshot.state.release() else {
            return;
        };
        self.refusal = None;
        self.apply = Some(ApplyProgress {
            target_version: release.version.clone(),
            from_version: snapshot.current_version.clone(),
            initiated: true,
            step: ApplyStep::Stopping,
            rolling_back: false,
            confirmed: false,
        });
    }

    /// The Server answered this Client's asking for the apply: under way, or
    /// refused for `refusal`, which ends the watch.
    pub fn apply_answered(&mut self, refusal: Option<String>) {
        match refusal {
            None => {
                if let Some(apply) = &mut self.apply {
                    apply.confirmed = true;
                }
            }
            Some(refusal) => {
                if self.apply.as_ref().is_some_and(|apply| apply.initiated) {
                    self.apply = None;
                }
                self.refusal = Some(refusal);
            }
        }
    }

    /// The apply this Client is watching, where it watches one.
    pub fn apply(&self) -> Option<&ApplyProgress> {
        self.apply.as_ref()
    }

    /// Takes what the helper's journal says, read while an apply is watched:
    /// none where it has not yet been written, or is gone.
    pub fn hear_journal(&mut self, journal: Option<&ApplyJournal>) {
        let (Some(apply), Some(journal)) = (&mut self.apply, journal) else {
            return;
        };
        if journal.target_version != apply.target_version {
            return;
        }
        apply.rolling_back = journal.phase == ApplyPhase::RollingBack;
        if let Some(step) = ApplyStep::of(journal.phase) {
            apply.step = apply.step.max(step);
        }
    }

    /// This machine's Server answered as `build`, `replaced` saying whether
    /// as another instance than last heard. Answering as another build than
    /// before while an apply is watched, Shaman was updated under this
    /// Client, which hands over; as the same build anew, the apply was rolled
    /// back, and is let go of. A Server of another build answering with no
    /// apply watched is no update of this Client's to hand over to.
    pub fn hear_connected(&mut self, build: &str, replaced: bool) -> Option<UpdateHandoff> {
        let previous = self.local_build.replace(build.to_owned());
        if self.apply.is_some()
            && previous
                .as_deref()
                .is_some_and(|previous| previous != build)
        {
            let initiated = self.apply.as_ref().is_some_and(|apply| apply.initiated);
            if let Some(apply) = &mut self.apply {
                apply.step = ApplyStep::Handoff;
                apply.rolling_back = false;
            }
            return Some(UpdateHandoff { initiated });
        }
        if replaced {
            self.apply = None;
        }
        // The reading a reconnect brings stands in for anything heard of the
        // instance that went.
        self.local_work = LocalWork::Unread;
        None
    }

    /// Why the last thing this Client asked of the updater was refused.
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    /// Notes why something this Client asked of the updater was refused, or
    /// that the last ask was answered.
    pub fn note_refusal(&mut self, refusal: Option<String>) {
        self.refusal = refusal;
    }

    /// The Sessions working on this machine, as last read.
    pub fn local_work(&self) -> &LocalWork {
        &self.local_work
    }

    /// Marks the Sessions working on this machine as being read.
    pub fn read_local_work(&mut self) {
        self.local_work = LocalWork::Reading;
    }

    /// Takes the Titles of the Sessions working on this machine, or that they
    /// could not be read.
    pub fn hear_local_work(&mut self, working: Option<Vec<String>>) {
        self.local_work = working.map_or(LocalWork::Failed, LocalWork::Read);
    }
}

/// `bytes` of `total` as a whole percentage, none of nothing.
fn percent(bytes: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    u8::try_from((u128::from(bytes.min(total)) * 100 / u128::from(total)).min(100)).unwrap_or(100)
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
