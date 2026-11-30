//! File Change diffs held for the open Session, and the Diff Sheet that opens
//! over the window to read them (ADR-0084, ADR-0085).
//!
//! A File Change's Activity carries only its [`FileChangeDiffSummary`]: for
//! each file, whether the Server kept a diff, the lines added and removed, and
//! why one was not kept where the reader is to be told (`TooLarge`). The
//! patches themselves are fetched on demand when the reader opens the File
//! Change in place or in the Diff Sheet, kept for as long as the Client holds
//! the Session, and asked for again when the Activity's summary moves to a new
//! revision.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, DiffNotKept, FileChange, FileChangeDiffSummary,
    FileChangeDiffs, FileDiff, FileDiffSummary, Outlook, SessionReference, SessionSnapshot, TurnId,
};

use crate::transcript::WorkKind;

/// What a file's diff place reads when its patch exceeded the Server's size
/// limits and was not kept.
pub const TOO_LARGE_TO_SHOW: &str = "Too large to show";

/// What a diff's place reads when fetching it failed for a reason other than
/// an Unreachable Remote.
pub const COULD_NOT_LOAD_DIFF: &str = "Couldn't load this diff.";

/// What asks for a failed diff again.
pub const TRY_AGAIN: &str = "Try again";

/// What a diff's place reads when the Session's Remote is Unreachable and the
/// diff has not yet been fetched: it loads on its own when the Remote answers.
pub fn remote_unreachable_diff(remote: &str) -> String {
    format!("{remote} is unreachable. This diff loads when it answers.")
}

/// How the Diff Sheet lays out a diff's two sides.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum DiffLayout {
    Unified,
    #[default]
    SideBySide,
}

/// Why asking a Server for a File Change's diffs failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileChangeDiffFailure {
    /// The Remote holding the Session could not be reached.
    RemoteUnreachable,
    /// Any other failure.
    Failed(String),
}

/// An ask for the diffs of one File Change at a known summary revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileChangeDiffRequest {
    pub session: SessionReference,
    pub activity_id: ActivityId,
    pub revision: u32,
}

/// What the open Diff Sheet's side list presents.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiffSheetSource {
    /// Opened from a Transcript row or Approval: the Turn's work Activities in
    /// Transcript order.
    Turn(TurnId),
    /// Opened from an entry in the Changes Section: every made File Change
    /// that touched this file, newest first.
    File(PathBuf),
}

/// The Diff Sheet standing over the window, opened either on a Turn's work or
/// on one file's history from the Changes Section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffSheet {
    pub source: DiffSheetSource,
    pub selected: ActivityId,
    pub layout: DiffLayout,
}

impl DiffSheet {
    /// The Turn id when the sheet was opened on a Turn's work.
    pub const fn turn_id(&self) -> Option<TurnId> {
        match &self.source {
            DiffSheetSource::Turn(turn_id) => Some(*turn_id),
            DiffSheetSource::File(_) => None,
        }
    }

    /// The file path when the sheet was opened from the Changes Section.
    pub fn file_path(&self) -> Option<&Path> {
        match &self.source {
            DiffSheetSource::Turn(_) => None,
            DiffSheetSource::File(path) => Some(path.as_path()),
        }
    }
}

/// What a view draws in a File Change's diff place, in place under its row or
/// in the Diff Sheet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileChangeDiffReading<'a> {
    /// No diff to show: none was kept (and none was omitted as too large), the
    /// File Change is still working, or a Remote from before the route
    /// answered none.
    NoDiff,
    /// The diffs are being fetched from the Session's Server.
    Loading,
    /// The Session's Remote is Unreachable; the diff will load automatically
    /// when it answers.
    Unreachable { remote: &'a str },
    /// Fetching the diffs failed; the reader may try again.
    Failed,
    /// The File Change's files ready to draw: each either a kept patch, too
    /// large to show, or paths alone.
    Ready(Vec<FileDiffSlot<'a>>),
}

/// One file of a ready File Change diff reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileDiffSlot<'a> {
    Kept {
        change: &'a FileChange,
        summary: &'a FileDiffSummary,
        patch: &'a str,
    },
    TooLarge {
        change: &'a FileChange,
        summary: &'a FileDiffSummary,
    },
    PathsOnly {
        change: &'a FileChange,
        summary: Option<&'a FileDiffSummary>,
    },
}

/// Whether `summary` names at least one file whose patch the Server kept.
pub fn summary_has_kept(summary: &FileChangeDiffSummary) -> bool {
    summary.files.iter().any(FileDiffSummary::is_kept)
}

/// Whether `summary` names at least one file that was omitted as too large.
pub fn summary_has_too_large(summary: &FileChangeDiffSummary) -> bool {
    summary
        .files
        .iter()
        .any(|file| file.reason_not_kept() == Some(DiffNotKept::TooLarge))
}

/// Whether `summary` has anything to show in a diff's place: a kept patch or
/// a file marked too large to show.
pub fn summary_has_showable(summary: &FileChangeDiffSummary) -> bool {
    summary_has_kept(summary) || summary_has_too_large(summary)
}

/// Whether `activity` is a settled File Change whose summary says it has a
/// diff (or a file too large to show) to open onto. A working File Change
/// shows its paths and no growing diff; one with no diff shows its paths alone
/// and does not open.
pub fn activity_can_open_diff(activity: &Activity) -> bool {
    matches!(
        activity,
        Activity::FileChange {
            status,
            diff_summary: Some(summary),
            ..
        } if *status != ActivityStatus::Active && summary_has_showable(summary)
    )
}

/// The work Activities of `turn_id` in `snapshot`, in Transcript order, that
/// the Diff Sheet's side list steps through.
pub fn turn_side_list(snapshot: &SessionSnapshot, turn_id: TurnId) -> Vec<&Activity> {
    let by_id: HashMap<ActivityId, &Activity> = snapshot
        .activities
        .iter()
        .map(|activity| (activity.id(), activity))
        .collect();
    let mut list = Vec::new();
    for item in &snapshot.transcript {
        if let shaman_protocol::TranscriptItem::Activity { activity_id } = item
            && let Some(&activity) = by_id.get(activity_id)
            && activity.turn_id() == Some(turn_id)
            && is_side_list_activity(activity)
        {
            list.push(activity);
        }
    }
    list
}

fn is_side_list_activity(activity: &Activity) -> bool {
    match activity {
        Activity::FileChange {
            changes,
            diff_summary,
            ..
        } => !changes.is_empty() || diff_summary.as_ref().is_some_and(summary_has_showable),
        _ => WorkKind::of(activity).is_some(),
    }
}

/// What the model holds of one File Change's fetched diffs.
#[derive(Clone, Debug, Eq, PartialEq)]
enum DiffState {
    Loading { revision: u32 },
    Loaded(FileChangeDiffs),
    Failed { revision: u32 },
    WaitingForRemote { revision: u32, remote: String },
}

impl DiffState {
    fn revision(&self) -> Option<u32> {
        match self {
            Self::Loading { revision }
            | Self::Failed { revision }
            | Self::WaitingForRemote { revision, .. } => Some(*revision),
            Self::Loaded(diffs) => Some(diffs.revision),
        }
    }

    fn is_answered_empty(&self) -> bool {
        matches!(
            self,
            Self::Loaded(diffs) if diffs.revision == 0 && diffs.files.is_empty()
        )
    }
}

#[derive(Clone, Debug)]
struct CacheEntry {
    version: u64,
    state: DiffState,
}

/// File Change diffs fetched for the Session the Client currently holds,
/// keyed by Activity and dropped when that Session is left or replaced.
#[derive(Clone, Debug, Default)]
pub(crate) struct FileDiffStore {
    session: Option<SessionReference>,
    entries: HashMap<ActivityId, CacheEntry>,
    version: u64,
}

impl FileDiffStore {
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn entry_version(&self, activity_id: ActivityId) -> u64 {
        self.entries
            .get(&activity_id)
            .map_or(0, |entry| entry.version)
    }

    pub(crate) fn clear(&mut self) {
        if self.session.is_some() || !self.entries.is_empty() {
            self.session = None;
            self.entries.clear();
            self.bump();
        }
    }

    /// Re-keys the cached Session reference and any unreachable-Remote label
    /// in one atomic pass when Remotes are renamed, keeping fetched diffs
    /// attached to the open Session instead of orphaning them.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        if let Some(session) = &mut self.session {
            renames.apply_reference(session);
        }
        let mut renamed_waiting = false;
        for entry in self.entries.values_mut() {
            if let DiffState::WaitingForRemote { remote, .. } = &mut entry.state
                && let Some(new_name) = renames.renamed_name(remote)
            {
                *remote = new_name.to_owned();
                renamed_waiting = true;
            }
        }
        if renamed_waiting {
            let version = self.bump();
            for entry in self.entries.values_mut() {
                if matches!(entry.state, DiffState::WaitingForRemote { .. }) {
                    entry.version = version;
                }
            }
        }
    }

    /// Clears cached entries that were still loading or had failed so they are
    /// requested afresh once this machine's Server answers again after a loss.
    pub(crate) fn clear_incomplete(&mut self) {
        let before = self.entries.len();
        self.entries.retain(|_, entry| {
            !matches!(
                entry.state,
                DiffState::Loading { .. } | DiffState::Failed { .. }
            )
        });
        if self.entries.len() != before {
            self.bump();
        }
    }

    /// Clears cached diffs if they belong to a removed Remote.
    pub(crate) fn forget_origin(&mut self, origin: &Outlook) {
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.origin == *origin)
        {
            self.clear();
        }
    }

    pub(crate) fn answered_empty(&self, activity_id: ActivityId) -> bool {
        self.entries
            .get(&activity_id)
            .is_some_and(|entry| entry.state.is_answered_empty())
    }

    fn bump(&mut self) -> u64 {
        self.version = self.version.wrapping_add(1);
        self.version
    }

    fn ensure_session(&mut self, session: &SessionReference) {
        if self.session.as_ref() != Some(session) {
            self.session = Some(session.clone());
            self.entries.clear();
            self.bump();
        }
    }

    fn set(&mut self, activity_id: ActivityId, state: DiffState) {
        if self
            .entries
            .get(&activity_id)
            .is_some_and(|entry| entry.state == state)
        {
            return;
        }
        let version = self.bump();
        self.entries
            .insert(activity_id, CacheEntry { version, state });
    }

    /// Ensures `activity_id`'s diffs at `summary.revision` are held or on
    /// their way, answering a request where the Server must be asked.
    pub(crate) fn request(
        &mut self,
        session: &SessionReference,
        activity_id: ActivityId,
        summary: &FileChangeDiffSummary,
        unreachable_remote: Option<&str>,
        force_retry: bool,
    ) -> Option<FileChangeDiffRequest> {
        if !summary_has_kept(summary) {
            return None;
        }
        self.ensure_session(session);
        if let Some(entry) = self.entries.get(&activity_id) {
            match &entry.state {
                DiffState::Loaded(diffs)
                    if diffs.revision == summary.revision
                        || (diffs.revision == 0 && diffs.files.is_empty()) =>
                {
                    return None;
                }
                DiffState::Loading { revision } if *revision == summary.revision => {
                    return None;
                }
                DiffState::Failed { revision } if *revision == summary.revision && !force_retry => {
                    return None;
                }
                DiffState::WaitingForRemote { revision, .. }
                    if *revision == summary.revision && unreachable_remote.is_some() =>
                {
                    return None;
                }
                _ => {}
            }
        }
        if let Some(remote) = unreachable_remote {
            self.set(
                activity_id,
                DiffState::WaitingForRemote {
                    revision: summary.revision,
                    remote: remote.to_owned(),
                },
            );
            return None;
        }
        self.set(
            activity_id,
            DiffState::Loading {
                revision: summary.revision,
            },
        );
        Some(FileChangeDiffRequest {
            session: session.clone(),
            activity_id,
            revision: summary.revision,
        })
    }

    /// Takes the answer to asking `session` for `activity_id`'s diffs at
    /// `revision`, answering another request where the Activity's summary
    /// moved while the ask was in flight (without evicting an in-flight or
    /// already-loaded newer revision).
    pub(crate) fn take_read(
        &mut self,
        session: &SessionReference,
        activity_id: ActivityId,
        revision: u32,
        current_summary: Option<&FileChangeDiffSummary>,
        unreachable_remote: Option<&str>,
        result: Result<FileChangeDiffs, FileChangeDiffFailure>,
    ) -> Option<FileChangeDiffRequest> {
        if self.session.as_ref() != Some(session) {
            return None;
        }
        let summary = current_summary?;
        if summary.revision != revision {
            // Do not evict an entry that already matches `summary.revision`,
            // and do not fetch if no entry is held (for example, after collapse).
            if self.entries.contains_key(&activity_id) {
                return self.request(session, activity_id, summary, unreachable_remote, false);
            }
            return None;
        }
        match result {
            Ok(diffs) => {
                self.set(activity_id, DiffState::Loaded(diffs));
                None
            }
            Err(FileChangeDiffFailure::RemoteUnreachable) => {
                if let Some(remote) = session.origin.remote_name() {
                    self.set(
                        activity_id,
                        DiffState::WaitingForRemote {
                            revision,
                            remote: remote.to_owned(),
                        },
                    );
                } else {
                    self.set(activity_id, DiffState::Failed { revision });
                }
                None
            }
            Err(FileChangeDiffFailure::Failed(_)) => {
                if let Some(remote) = unreachable_remote {
                    self.set(
                        activity_id,
                        DiffState::WaitingForRemote {
                            revision,
                            remote: remote.to_owned(),
                        },
                    );
                } else {
                    self.set(activity_id, DiffState::Failed { revision });
                }
                None
            }
        }
    }

    /// Drops cached entries whose Activity's summary revision moved (or
    /// disappeared), and requests diffs for every File Change that is
    /// currently displayed (settled, or active while gated by an Approval) and
    /// has kept patches not yet held at its current revision.
    pub(crate) fn reconcile_summaries(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
        is_displayed: impl Fn(ActivityId) -> bool,
        allow_active: impl Fn(ActivityId) -> bool,
        unreachable_remote: Option<&str>,
    ) -> Vec<FileChangeDiffRequest> {
        let same_session = self.session.as_ref() == Some(session);
        let mut requests = Vec::new();
        for activity in &snapshot.activities {
            let Activity::FileChange {
                id,
                status,
                diff_summary,
                ..
            } = activity
            else {
                continue;
            };
            if same_session {
                let current_rev = diff_summary.as_ref().map(|s| s.revision);
                let stale = self.entries.get(id).is_some_and(|entry| {
                    !entry.state.is_answered_empty() && entry.state.revision() != current_rev
                });
                if stale {
                    self.entries.remove(id);
                    self.bump();
                }
            }
            if (*status != ActivityStatus::Active || allow_active(*id))
                && is_displayed(*id)
                && let Some(summary) = diff_summary
                && summary_has_kept(summary)
                && let Some(request) =
                    self.request(session, *id, summary, unreachable_remote, false)
            {
                requests.push(request);
            }
        }
        requests
    }

    /// Retries every File Change diff waiting on `origin` once `origin`
    /// answers again.
    pub(crate) fn retry_waiting_for_remote(
        &mut self,
        session: &SessionReference,
        snapshot: &SessionSnapshot,
        origin: &Outlook,
        allow_active: impl Fn(ActivityId) -> bool,
    ) -> Vec<FileChangeDiffRequest> {
        if self.session.as_ref() != Some(session) || &session.origin != origin {
            return Vec::new();
        }
        let waiting: Vec<ActivityId> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| {
                matches!(entry.state, DiffState::WaitingForRemote { .. }).then_some(id)
            })
            .collect();
        let mut requests = Vec::new();
        for activity_id in waiting {
            let summary = snapshot
                .activities
                .iter()
                .find_map(|activity| match activity {
                    Activity::FileChange {
                        id,
                        status,
                        diff_summary: Some(summary),
                        ..
                    } if *id == activity_id
                        && (*status != ActivityStatus::Active || allow_active(*id)) =>
                    {
                        Some(summary)
                    }
                    _ => None,
                });
            match summary {
                Some(summary) if summary_has_kept(summary) => {
                    self.set(
                        activity_id,
                        DiffState::Loading {
                            revision: summary.revision,
                        },
                    );
                    requests.push(FileChangeDiffRequest {
                        session: session.clone(),
                        activity_id,
                        revision: summary.revision,
                    });
                }
                _ => {
                    self.entries.remove(&activity_id);
                    self.bump();
                }
            }
        }
        requests
    }

    /// What a view draws in `activity`'s diff place. When `allow_active` is
    /// true (a File Change gated by a live Approval), a proposed diff is read
    /// even while the File Change is still `Active`.
    pub(crate) fn reading<'a>(
        &'a self,
        activity: &'a Activity,
        unreachable_remote: Option<&'a str>,
        allow_active: bool,
    ) -> FileChangeDiffReading<'a> {
        let Activity::FileChange {
            id,
            status,
            changes,
            diff_summary: Some(summary),
            ..
        } = activity
        else {
            return FileChangeDiffReading::NoDiff;
        };
        if (*status == ActivityStatus::Active && !allow_active) || !summary_has_showable(summary) {
            return FileChangeDiffReading::NoDiff;
        }
        if !summary_has_kept(summary) {
            return FileChangeDiffReading::Ready(slots_for(changes, summary, &[]));
        }
        match self.entries.get(id).map(|entry| &entry.state) {
            Some(DiffState::Loaded(diffs)) => {
                if diffs.revision == 0 && diffs.files.is_empty() {
                    if summary_has_too_large(summary) {
                        FileChangeDiffReading::Ready(slots_for(changes, summary, &[]))
                    } else {
                        FileChangeDiffReading::NoDiff
                    }
                } else if diffs.revision == summary.revision {
                    FileChangeDiffReading::Ready(slots_for(changes, summary, &diffs.files))
                } else {
                    waiting_or_loading(unreachable_remote)
                }
            }
            Some(DiffState::Failed { revision }) if *revision == summary.revision => {
                if let Some(remote) = unreachable_remote {
                    FileChangeDiffReading::Unreachable { remote }
                } else {
                    FileChangeDiffReading::Failed
                }
            }
            Some(DiffState::WaitingForRemote { remote, .. }) => {
                FileChangeDiffReading::Unreachable {
                    remote: remote.as_str(),
                }
            }
            Some(DiffState::Loading { .. } | DiffState::Failed { .. }) | None => {
                waiting_or_loading(unreachable_remote)
            }
        }
    }

    /// What a view draws in the Diff Sheet for one specific file (`target_path`)
    /// inside `activity`, as when opened from the Changes Section.
    pub(crate) fn reading_for_file<'a>(
        &'a self,
        activity: &'a Activity,
        target_path: &Path,
        unreachable_remote: Option<&'a str>,
        allow_active: bool,
    ) -> FileChangeDiffReading<'a> {
        let Activity::FileChange {
            id,
            status,
            changes,
            diff_summary: Some(summary),
            ..
        } = activity
        else {
            return FileChangeDiffReading::NoDiff;
        };
        if *status == ActivityStatus::Active && !allow_active {
            return FileChangeDiffReading::NoDiff;
        }
        let Some(change) = changes.iter().find(|change| {
            change_path(change) == Some(target_path)
                || matches!(
                    change,
                    FileChange::Update {
                        moved_to: Some(dest),
                        ..
                    } if dest == target_path
                )
        }) else {
            return FileChangeDiffReading::NoDiff;
        };
        let file_summary = summary
            .file(target_path)
            .or_else(|| change_path(change).and_then(|path| summary.file(path)));
        let Some(file_summary) = file_summary else {
            return FileChangeDiffReading::NoDiff;
        };
        if file_summary.reason_not_kept() == Some(DiffNotKept::TooLarge) {
            return FileChangeDiffReading::Ready(vec![FileDiffSlot::TooLarge {
                change,
                summary: file_summary,
            }]);
        }
        if !file_summary.is_kept() {
            return FileChangeDiffReading::NoDiff;
        }
        match self.entries.get(id).map(|entry| &entry.state) {
            Some(DiffState::Loaded(diffs)) => {
                if diffs.revision == 0 && diffs.files.is_empty() {
                    FileChangeDiffReading::NoDiff
                } else if diffs.revision == summary.revision {
                    if let Some(diff) = diffs.files.iter().find(|d| d.path == file_summary.path()) {
                        FileChangeDiffReading::Ready(vec![FileDiffSlot::Kept {
                            change,
                            summary: file_summary,
                            patch: &diff.patch,
                        }])
                    } else {
                        FileChangeDiffReading::NoDiff
                    }
                } else {
                    waiting_or_loading(unreachable_remote)
                }
            }
            Some(DiffState::Failed { revision }) if *revision == summary.revision => {
                if let Some(remote) = unreachable_remote {
                    FileChangeDiffReading::Unreachable { remote }
                } else {
                    FileChangeDiffReading::Failed
                }
            }
            Some(DiffState::WaitingForRemote { remote, .. }) => {
                FileChangeDiffReading::Unreachable {
                    remote: remote.as_str(),
                }
            }
            Some(DiffState::Loading { .. } | DiffState::Failed { .. }) | None => {
                waiting_or_loading(unreachable_remote)
            }
        }
    }
}

fn waiting_or_loading(unreachable_remote: Option<&str>) -> FileChangeDiffReading<'_> {
    match unreachable_remote {
        Some(remote) => FileChangeDiffReading::Unreachable { remote },
        None => FileChangeDiffReading::Loading,
    }
}

fn change_path(change: &FileChange) -> Option<&Path> {
    match change {
        FileChange::Add { path }
        | FileChange::Delete { path }
        | FileChange::Update { path, .. } => Some(path.as_path()),
        FileChange::Unknown => None,
    }
}

fn slots_for<'a>(
    changes: &'a [FileChange],
    summary: &'a FileChangeDiffSummary,
    fetched: &'a [FileDiff],
) -> Vec<FileDiffSlot<'a>> {
    changes
        .iter()
        .map(|change| {
            let file_summary = change_path(change).and_then(|path| summary.file(path));
            match file_summary {
                Some(file_summary) if file_summary.is_kept() => {
                    if let Some(diff) = fetched.iter().find(|diff| diff.path == file_summary.path())
                    {
                        FileDiffSlot::Kept {
                            change,
                            summary: file_summary,
                            patch: &diff.patch,
                        }
                    } else {
                        FileDiffSlot::PathsOnly {
                            change,
                            summary: Some(file_summary),
                        }
                    }
                }
                Some(file_summary)
                    if file_summary.reason_not_kept() == Some(DiffNotKept::TooLarge) =>
                {
                    FileDiffSlot::TooLarge {
                        change,
                        summary: file_summary,
                    }
                }
                other => FileDiffSlot::PathsOnly {
                    change,
                    summary: other,
                },
            }
        })
        .collect()
}
