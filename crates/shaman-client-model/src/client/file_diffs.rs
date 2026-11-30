//! File Change diffs and the Diff Sheet on [`ClientModel`]: readings,
//! on-demand fetching, invalidation when an Activity's diffs move, and
//! automatic loading when an Unreachable Remote answers again.

use std::path::{Path, PathBuf};

use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, FileChangeDiffs, Outlook, SessionReference,
};

use super::ClientModel;
use crate::{
    changes::{ChangedFile, ChangesReading, FileChangeHistoryEntry, derive_changed_files},
    file_diffs::{
        DiffLayout, DiffSheet, DiffSheetSource, FileChangeDiffFailure, FileChangeDiffReading,
        FileChangeDiffRequest, activity_can_open_diff, summary_has_too_large, turn_side_list,
    },
    transcript::FoldStep,
};

impl ClientModel {
    /// Whether the open Session's Origin is an Unreachable Remote, returning
    /// its name if so.
    pub(crate) fn open_session_unreachable_remote(&self) -> Option<&str> {
        let origin = &self.open.reference()?.origin;
        self.connection
            .is_unreachable(origin)
            .then(|| origin.remote_name())
            .flatten()
    }

    /// Whether `activity` (in the open Session) can open onto a diff or a
    /// "Too large to show" reading: settled, carrying a diff summary with
    /// something to show, and not answered empty by a Remote from before the
    /// route.
    pub fn file_change_can_open(&self, activity: &Activity) -> bool {
        if !activity_can_open_diff(activity) {
            return false;
        }
        let Activity::FileChange {
            id,
            diff_summary: Some(summary),
            ..
        } = activity
        else {
            return false;
        };
        if self.file_diffs.answered_empty(*id) && !summary_has_too_large(summary) {
            return false;
        }
        true
    }

    /// Whether `activity` (settled or gated by a live Approval) carries a
    /// showable diff summary and was not answered empty by a Remote from
    /// before the route.
    pub(crate) fn file_change_has_showable_diff(&self, activity: &Activity) -> bool {
        let Activity::FileChange {
            id,
            diff_summary: Some(summary),
            ..
        } = activity
        else {
            return false;
        };
        if !crate::file_diffs::summary_has_showable(summary) {
            return false;
        }
        if self.file_diffs.answered_empty(*id) && !summary_has_too_large(summary) {
            return false;
        }
        true
    }

    /// What a view draws in `activity`'s diff place: under its row in the
    /// Transcript, inside an Approval panel, or in the Diff Sheet.
    pub fn file_change_diff_reading<'a>(
        &'a self,
        activity: &'a Activity,
    ) -> FileChangeDiffReading<'a> {
        let allow_active = self.is_gated_by_live_approval(activity.id());
        self.file_diffs.reading(
            activity,
            self.open_session_unreachable_remote(),
            allow_active,
        )
    }

    /// What the Diff Sheet draws for one specific file (`target_path`) inside
    /// `activity`, when opened from the Changes Section.
    pub fn file_change_diff_reading_for_file<'a>(
        &'a self,
        activity: &'a Activity,
        target_path: &Path,
    ) -> FileChangeDiffReading<'a> {
        let allow_active = self.is_gated_by_live_approval(activity.id());
        self.file_diffs.reading_for_file(
            activity,
            target_path,
            self.open_session_unreachable_remote(),
            allow_active,
        )
    }

    /// The open Session's changed files, derived from its Transcript:
    /// `ChangesReading::AwaitingTranscript` while a Session is opening and has
    /// no snapshot yet, and `ChangesReading::Ready` otherwise (empty on the
    /// Landing, beside a Provisional Session, or when nothing has changed).
    pub fn changed_files(&self) -> ChangesReading {
        if self.open.route().is_none() {
            return ChangesReading::Ready(Vec::new());
        }
        let Some(snapshot) = self.open.snapshot() else {
            return ChangesReading::AwaitingTranscript;
        };
        ChangesReading::Ready(derive_changed_files(snapshot, |activity_id| {
            self.file_diffs.answered_empty(activity_id)
        }))
    }

    /// Monotonic version of the cached diff state for `activity_id` in the open
    /// Session, bumping whenever its fetched diff, failure, or revision changes.
    pub fn file_change_diff_version(&self, activity_id: ActivityId) -> u64 {
        self.file_diffs.entry_version(activity_id)
    }

    /// The Diff Sheet standing over the window, if open.
    pub fn diff_sheet(&self) -> Option<&DiffSheet> {
        self.diff_sheet.as_ref()
    }

    /// The Activities listed in the open Diff Sheet's side list: the Turn's
    /// work Activities in Transcript order when opened from a Transcript row,
    /// or the file's made File Changes newest first when opened from the
    /// Changes Section. Empty when the sheet is shut or its Session is not
    /// hydrated.
    pub fn diff_sheet_side_list(&self) -> Vec<&Activity> {
        let (Some(sheet), Some(snapshot)) = (&self.diff_sheet, self.open.snapshot()) else {
            return Vec::new();
        };
        match &sheet.source {
            DiffSheetSource::Turn(turn_id) => turn_side_list(snapshot, *turn_id),
            DiffSheetSource::File(path) => {
                let Some(entry) = self
                    .changed_files()
                    .entries()
                    .iter()
                    .find(|file| file.path == *path)
                    .cloned()
                else {
                    return Vec::new();
                };
                entry
                    .history
                    .iter()
                    .filter_map(|item| {
                        snapshot
                            .activities
                            .iter()
                            .find(|activity| activity.id() == item.activity_id)
                    })
                    .collect()
            }
        }
    }

    /// The [`ChangedFile`] entry whose history the open Diff Sheet is showing,
    /// or `None` when the sheet is shut or was opened from a Transcript row.
    pub fn diff_sheet_file_entry(&self) -> Option<ChangedFile> {
        let sheet = self.diff_sheet.as_ref()?;
        let path = sheet.file_path()?;
        self.changed_files()
            .entries()
            .iter()
            .find(|entry| entry.path == path)
            .cloned()
    }

    /// The selected history entry when the Diff Sheet is showing a file's
    /// history from the Changes Section.
    pub fn diff_sheet_selected_history_entry(&self) -> Option<FileChangeHistoryEntry> {
        let sheet = self.diff_sheet.as_ref()?;
        let entry = self.diff_sheet_file_entry()?;
        entry
            .history
            .into_iter()
            .find(|item| item.activity_id == sheet.selected)
    }

    /// The Activity currently selected in the open Diff Sheet.
    pub fn diff_sheet_selected(&self) -> Option<&Activity> {
        let sheet = self.diff_sheet.as_ref()?;
        self.open
            .snapshot()?
            .activities
            .iter()
            .find(|activity| activity.id() == sheet.selected)
    }

    /// Ensures the diffs for `activity_id` in the open Session are fetched if
    /// it is a settled File Change (or an active File Change gated by a live
    /// Approval) with kept diffs and not already held for its current revision.
    pub(crate) fn request_file_change_diffs(
        &mut self,
        activity_id: ActivityId,
        force_retry: bool,
    ) -> Option<FileChangeDiffRequest> {
        let session = self.open.reference()?.clone();
        let allow_active = self.is_gated_by_live_approval(activity_id);
        let summary =
            self.open
                .snapshot()?
                .activities
                .iter()
                .find_map(|activity| match activity {
                    Activity::FileChange {
                        id,
                        status,
                        diff_summary: Some(summary),
                        ..
                    } if *id == activity_id
                        && (*status != ActivityStatus::Active || allow_active) =>
                    {
                        Some(summary.clone())
                    }
                    _ => None,
                })?;
        let unreachable = self.open_session_unreachable_remote().map(str::to_owned);
        self.file_diffs.request(
            &session,
            activity_id,
            &summary,
            unreachable.as_deref(),
            force_retry,
        )
    }

    /// Opens the Diff Sheet on `activity_id` in the open Session, even where
    /// its Remote is Unreachable or its diff failed to load.
    pub(crate) fn open_diff_sheet(
        &mut self,
        activity_id: ActivityId,
    ) -> Option<FileChangeDiffRequest> {
        let turn_id = self
            .open
            .snapshot()?
            .activities
            .iter()
            .find(|activity| activity.id() == activity_id)
            .and_then(Activity::turn_id)?;
        self.diff_sheet = Some(DiffSheet {
            source: DiffSheetSource::Turn(turn_id),
            selected: activity_id,
            layout: self.diff_sheet_layout,
        });
        self.request_file_change_diffs(activity_id, false)
    }

    /// Opens the Diff Sheet from an entry in the Changes Section on `path`'s
    /// latest made File Change, with the file's history as its side list.
    /// Does nothing when none of the file's made File Changes has a showable
    /// diff.
    pub(crate) fn open_file_diff_sheet(&mut self, path: PathBuf) -> Option<FileChangeDiffRequest> {
        let entry = self
            .changed_files()
            .entries()
            .iter()
            .find(|entry| entry.path == path)?
            .clone();
        if !entry.can_open || entry.history.is_empty() {
            return None;
        }
        let latest = entry.latest_activity_id();
        self.diff_sheet = Some(DiffSheet {
            source: DiffSheetSource::File(entry.path),
            selected: latest,
            layout: self.diff_sheet_layout,
        });
        self.request_file_change_diffs(latest, false)
    }

    /// Shuts the Diff Sheet.
    pub(crate) fn close_diff_sheet(&mut self) {
        self.diff_sheet = None;
    }

    /// Selects `activity_id` in the open Diff Sheet, requesting its diffs if
    /// needed.
    pub(crate) fn select_diff_sheet_activity(
        &mut self,
        activity_id: ActivityId,
    ) -> Option<FileChangeDiffRequest> {
        let valid = self
            .diff_sheet_side_list()
            .iter()
            .any(|activity| activity.id() == activity_id);
        if !valid {
            return None;
        }
        if let Some(sheet) = self.diff_sheet.as_mut() {
            sheet.selected = activity_id;
        }
        self.request_file_change_diffs(activity_id, false)
    }

    /// Steps the open Diff Sheet's selection by `delta` (negative for up,
    /// positive for down), clamped to the side list's ends.
    pub(crate) fn step_diff_sheet(&mut self, delta: i32) -> Option<FileChangeDiffRequest> {
        let ids: Vec<ActivityId> = self
            .diff_sheet_side_list()
            .into_iter()
            .map(Activity::id)
            .collect();
        if ids.is_empty() {
            return None;
        }
        let current = self.diff_sheet.as_ref()?.selected;
        let at = ids.iter().position(|&id| id == current).unwrap_or(0);
        let next = if delta < 0 {
            at.saturating_sub(delta.unsigned_abs() as usize)
        } else {
            at.saturating_add(delta as usize).min(ids.len() - 1)
        };
        let target = ids[next];
        if target == current {
            return None;
        }
        if let Some(sheet) = self.diff_sheet.as_mut() {
            sheet.selected = target;
        }
        self.request_file_change_diffs(target, false)
    }

    /// Sets the Diff Sheet's layout (unified or side by side), remembered for
    /// subsequent openings while the Client runs.
    pub(crate) fn set_diff_sheet_layout(&mut self, layout: DiffLayout) {
        self.diff_sheet_layout = layout;
        if let Some(sheet) = self.diff_sheet.as_mut() {
            sheet.layout = layout;
        }
    }

    /// Takes the answer to asking a Server for one File Change's diffs.
    pub(crate) fn take_file_change_diffs_read(
        &mut self,
        session: SessionReference,
        activity_id: ActivityId,
        revision: u32,
        result: Result<FileChangeDiffs, FileChangeDiffFailure>,
    ) -> Option<FileChangeDiffRequest> {
        if self.open.reference() != Some(&session) {
            return None;
        }
        let current_summary = self.open.snapshot().and_then(|snapshot| {
            snapshot
                .activities
                .iter()
                .find_map(|activity| match activity {
                    Activity::FileChange {
                        id,
                        diff_summary: Some(summary),
                        ..
                    } if *id == activity_id => Some(summary.clone()),
                    _ => None,
                })
        });
        let unreachable = self.open_session_unreachable_remote().map(str::to_owned);
        self.file_diffs.take_read(
            &session,
            activity_id,
            revision,
            current_summary.as_ref(),
            unreachable.as_deref(),
            result,
        )
    }

    /// Reconciles cached File Change diffs against the open Session's latest
    /// snapshot: drops any whose summary revision moved, keeps an open Diff
    /// Sheet following renames, and requests diffs for every File Change that
    /// is currently displayed (open in place, selected in the Diff Sheet, or
    /// gated by the open Approval).
    pub(crate) fn reconcile_file_change_diffs(&mut self) -> Vec<FileChangeDiffRequest> {
        if self.diff_sheet.is_some() {
            self.reconcile_diff_sheet_selection();
        }
        let (Some(session), Some(snapshot)) = (self.open.reference(), self.open.snapshot()) else {
            return Vec::new();
        };
        let session = session.clone();
        let unreachable = self.open_session_unreachable_remote().map(str::to_owned);
        let sheet_selected = self.diff_sheet.as_ref().map(|sheet| sheet.selected);
        let approval_gated = self.open_approval_gated_file_change().map(Activity::id);
        let view = self.views.get(&session);
        let default_folds = crate::transcript::TranscriptFolds::opening_at(
            self.settings.transcript.default_fold_posture,
        );
        let is_displayed = |activity_id: ActivityId| {
            if sheet_selected == Some(activity_id) || approval_gated == Some(activity_id) {
                return true;
            }
            let Some(activity) = snapshot
                .activities
                .iter()
                .find(|activity| activity.id() == activity_id)
            else {
                return false;
            };
            let step = match view {
                Some(view) => {
                    view.read(|folds, _, _| crate::transcript::resolved_fold_step(folds, activity))
                }
                None => crate::transcript::resolved_fold_step(&default_folds, activity),
            };
            step == FoldStep::Expanded
        };
        let allow_active = |activity_id: ActivityId| {
            crate::approval::is_gated_by_live_approval(snapshot, activity_id)
        };
        self.file_diffs.reconcile_summaries(
            &session,
            snapshot,
            is_displayed,
            allow_active,
            unreachable.as_deref(),
        )
    }

    /// Retries every File Change diff waiting on `origin` once `origin`
    /// answers again.
    pub(crate) fn retry_waiting_file_change_diffs(
        &mut self,
        origin: &Outlook,
    ) -> Vec<FileChangeDiffRequest> {
        let (Some(session), Some(snapshot)) = (self.open.reference(), self.open.snapshot()) else {
            return Vec::new();
        };
        let session = session.clone();
        let allow_active = |activity_id: ActivityId| {
            crate::approval::is_gated_by_live_approval(snapshot, activity_id)
        };
        self.file_diffs
            .retry_waiting_for_remote(&session, snapshot, origin, allow_active)
    }

    /// Re-fetches any displayed File Change diff whose previous read was cut
    /// off or failed when this machine's Server went away.
    pub(crate) fn retry_incomplete_file_change_diffs(&mut self) -> Vec<FileChangeDiffRequest> {
        self.file_diffs.clear_incomplete();
        self.reconcile_file_change_diffs()
    }

    /// Keeps the open Diff Sheet's selected Activity valid after a fresh
    /// snapshot hydrates or updates the same Session: follows a renamed file in
    /// file-history mode, falls back to the first Activity in the side list, or
    /// closes the sheet if the side list is empty.
    pub(crate) fn reconcile_diff_sheet_selection(&mut self) {
        let Some(sheet) = self.diff_sheet.clone() else {
            return;
        };
        if let DiffSheetSource::File(path) = &sheet.source {
            let files = self.changed_files();
            let matched = files
                .entries()
                .iter()
                .find(|entry| entry.path == *path)
                .or_else(|| {
                    files.entries().iter().find(|entry| {
                        entry
                            .history
                            .iter()
                            .any(|item| item.activity_id == sheet.selected)
                    })
                });
            match matched {
                Some(entry) if !entry.history.is_empty() => {
                    let selected = if entry
                        .history
                        .iter()
                        .any(|item| item.activity_id == sheet.selected)
                    {
                        sheet.selected
                    } else {
                        entry.latest_activity_id()
                    };
                    if let Some(current) = self.diff_sheet.as_mut() {
                        current.source = DiffSheetSource::File(entry.path.clone());
                        current.selected = selected;
                    }
                }
                _ => self.diff_sheet = None,
            }
            return;
        }
        let ids: Vec<ActivityId> = self
            .diff_sheet_side_list()
            .into_iter()
            .map(Activity::id)
            .collect();
        if ids.contains(&sheet.selected) {
            return;
        }
        match ids.first().copied() {
            Some(first) => {
                if let Some(current) = self.diff_sheet.as_mut() {
                    current.selected = first;
                }
            }
            None => self.diff_sheet = None,
        }
    }

    /// Clears cached File Change diffs and closes the Diff Sheet when the
    /// open Session is left or replaced.
    pub(crate) fn clear_file_change_diffs(&mut self) {
        self.file_diffs.clear();
        self.diff_sheet = None;
    }
}

#[cfg(test)]
mod tests;
