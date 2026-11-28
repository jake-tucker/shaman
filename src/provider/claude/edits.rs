//! Claude's edit tools, and what Claude reports of an edit's content turned into the diffs the
//! Server keeps (ADR-0085).
//!
//! Claude says what an edit does twice. Before it writes, the `can_use_tool` request of the
//! Approval holds the strings an Edit replaces, or the text a Write puts in place, and no place in
//! the file. The file is untouched then, since the CLI waits on the Approval, so the Server reads
//! it, makes the edit as Claude will, and builds the hunks: [`ProposedEdit`]. After the write, the
//! tool's result holds Claude's own hunks, the whole original file and the strings again:
//! [`ReportedEdit`].
//!
//! Claude's own hunks write each tab that leads a line as two spaces, as the CLI draws them for a
//! terminal (seen against 2.1.322, docs/validation/0831-claude-file-change-diffs.md). So the
//! Server makes the edit again from the original file and the strings, and keeps what it built
//! where that is Claude's own hunks once their tabs are allowed for, and Claude's own hunks
//! wherever the two differ in any other way: only Claude knows what it wrote, and the result's
//! strings are not always it, since Claude puts the file's own quotes back into a string it found
//! by evening them out. Both are built with three lines of context, as Claude gives them.
//!
//! Every way of failing gives no diff and nothing more: a file missing, unreadable, not a regular
//! file, not UTF-8 or too large; a string not found in it, or found more than once where it was to
//! be replaced once; a tool whose input is no text edit, as a notebook's is. The change still goes
//! ahead as Claude makes it; only its diff waits for completion, or is never had.

use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde_json::Value;
use similar::{Algorithm, ChangeTag, TextDiff};

use crate::{
    protocol::FileChange,
    provider::{ReportedDiffBody, ReportedFileDiff},
};

/// The most text of one file the Server reads, or diffs, to build its hunks. Past it the file gets
/// no diff before the write, and after it the result's own hunks stand.
pub(super) const MAX_SOURCE_BYTES: u64 = 1024 * 1024;

/// How long the Server waits on reading a file for an Approval's diff before offering the Approval
/// without one, so a file on a stalled mount holds up nothing past it. Building the diff a
/// completion reports is given as long, after which Claude's own hunks stand.
pub(super) const DIFF_WORK_TIMEOUT: Duration = Duration::from_secs(2);

/// How long building one file's hunks may search for the smallest diff. Past it the diff is still
/// whole and right, only larger than it need be, so nothing ever waits on it.
const DIFF_DEADLINE: Duration = Duration::from_millis(100);

/// How many lines of context Claude gives a hunk.
const CONTEXT_LINES: usize = 3;

/// The ranges of a hunk of Claude's own `structuredPatch`, in the order a `@@` line writes them.
const STRUCTURED_HUNK_FIELDS: [&str; 4] = ["oldStart", "oldLines", "newStart", "newLines"];

/// The mark a file's text may begin with, which Claude keeps as part of its first line.
const BYTE_ORDER_MARK: char = '\u{feff}';

/// How the text of a file the Server builds a diff against is read: [`read_source`], but for a
/// test that has to see a read that does not finish.
pub(super) type SourceReader = Arc<dyn Fn(&Path) -> Option<String> + Send + Sync>;

/// The reader every Session's Claude adapter reads files with.
pub(super) fn source_reader() -> SourceReader {
    Arc::new(read_source)
}

/// One of the tools whose uses are File Changes, by what it does to the file it names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EditTool {
    /// Edit or MultiEdit, changing the file named by `file_path` in place, or creating it from
    /// nothing where its one string to replace is empty.
    Edit,
    /// NotebookEdit, changing the notebook named by `notebook_path` in place.
    NotebookEdit,
    /// Write, replacing or creating the whole file named by `file_path`.
    Write,
}

impl EditTool {
    /// The file a use names in its completed input, as Claude named it.
    pub(super) fn path(self, input: &Value) -> Option<PathBuf> {
        let field = match self {
            Self::Edit | Self::Write => "file_path",
            Self::NotebookEdit => "notebook_path",
        };
        input
            .get(field)?
            .as_str()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    }

    /// The change a use makes, read from its completed input: an Update of the file it names, or,
    /// for a Write or for an Edit replacing nothing that names a file absent right now — as its
    /// tool use closes, before it runs — an Add. The CLI shares the Server's filesystem, and a
    /// relative path names a file where it works. The path is recorded as Claude named it, and
    /// input naming none changes nothing.
    pub(super) fn change(self, input: &Value, execution_directory: &Path) -> Option<FileChange> {
        let path = self.path(input)?;
        let creates = match self {
            Self::Write => true,
            Self::Edit => {
                matches!(Edit::requested(self, input), Some(Edit::Replace(replacements))
                    if matches!(replacements.as_slice(), [only] if only.old.is_empty()))
            }
            Self::NotebookEdit => false,
        };
        Some(if creates && !execution_directory.join(&path).exists() {
            FileChange::Add { path }
        } else {
            FileChange::Update {
                path,
                moved_to: None,
            }
        })
    }
}

/// One replacement an Edit makes: `old` by `new`, at its one place in the file, or at every place
/// where `replace_all` says so.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Replacement {
    old: String,
    new: String,
    replace_all: bool,
}

/// The names one replacement's fields go by: the request's own, or a result's.
struct ReplacementFields {
    old: &'static str,
    new: &'static str,
    replace_all: &'static str,
}

/// A replacement as the tool's input, and MultiEdit's list of edits, name its fields.
const REQUESTED: ReplacementFields = ReplacementFields {
    old: "old_string",
    new: "new_string",
    replace_all: "replace_all",
};

/// A replacement as an Edit's result names its fields.
const REPORTED: ReplacementFields = ReplacementFields {
    old: "oldString",
    new: "newString",
    replace_all: "replaceAll",
};

impl Replacement {
    fn read(value: &Value, fields: &ReplacementFields) -> Option<Self> {
        Some(Self {
            old: value.get(fields.old)?.as_str()?.to_owned(),
            new: value.get(fields.new)?.as_str()?.to_owned(),
            replace_all: value
                .get(fields.replace_all)
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    /// Every replacement of MultiEdit's `edits`, in order; `None` where there is none, or one
    /// will not read.
    fn each_of(edits: &Value) -> Option<Vec<Self>> {
        edits
            .as_array()?
            .iter()
            .map(|edit| Self::read(edit, &REQUESTED))
            .collect::<Option<Vec<_>>>()
            .filter(|edits| !edits.is_empty())
    }
}

/// What a use of one of Claude's edit tools does to the text of the file it names.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Edit {
    /// Edit's one replacement, or MultiEdit's several made in order.
    Replace(Vec<Replacement>),
    /// Write's whole text, in place of whatever the file held.
    Write(String),
}

impl Edit {
    /// The edit a use of `tool` makes, from its `input`. A notebook's edit makes none this reads.
    fn requested(tool: EditTool, input: &Value) -> Option<Self> {
        match tool {
            EditTool::Edit => match input.get("edits") {
                Some(edits) => Replacement::each_of(edits).map(Self::Replace),
                None => Replacement::read(input, &REQUESTED).map(|only| Self::Replace(vec![only])),
            },
            EditTool::Write => Some(Self::Write(input.get("content")?.as_str()?.to_owned())),
            EditTool::NotebookEdit => None,
        }
    }

    /// The whole text of a file this edit creates: a Write's, or an Edit's replacing nothing.
    fn created_text(&self) -> Option<&str> {
        match self {
            Self::Write(text) => Some(text),
            Self::Replace(replacements) => match replacements.as_slice() {
                [only] if only.old.is_empty() => Some(&only.new),
                _ => None,
            },
        }
    }

    /// `original` as this edit leaves it, made as Claude makes it (2.1.322): each replacement in
    /// turn, its string found once in the text the ones before it left unless it replaces every
    /// place, and an empty replacement taking the newline after its string where the string ends
    /// without one; a Write's text given the mark the file began with where the text has none and
    /// is not empty.
    /// `None` where Claude would refuse the edit: a string not found, found more than once, or
    /// within what an earlier replacement wrote, or an edit that changes nothing.
    fn applied_to(&self, original: &str) -> Option<String> {
        let replacements = match self {
            Self::Write(text) => {
                let text = if original.starts_with(BYTE_ORDER_MARK)
                    && !text.is_empty()
                    && !text.starts_with(BYTE_ORDER_MARK)
                {
                    format!("{BYTE_ORDER_MARK}{text}")
                } else {
                    text.clone()
                };
                return (text != original).then_some(text);
            }
            Self::Replace(replacements) => replacements,
        };
        let mut text = original.to_owned();
        let mut written: Vec<&str> = Vec::new();
        for Replacement {
            old,
            new,
            replace_all,
        } in replacements
        {
            if old.is_empty() {
                // A string of nothing writes a file that holds nothing but blanks anew.
                if !text.trim().is_empty() {
                    return None;
                }
                text.clone_from(new);
                written.push(new);
                continue;
            }
            let found = text.match_indices(old.as_str()).count();
            if found == 0 || (found > 1 && !replace_all) {
                return None;
            }
            if written.iter().any(|written| written.contains(old.as_str())) {
                return None;
            }
            let with_newline = format!("{old}\n");
            let old = if new.is_empty() && !old.ends_with('\n') && text.contains(&with_newline) {
                with_newline.as_str()
            } else {
                old.as_str()
            };
            text = if *replace_all {
                text.replace(old, new)
            } else {
                text.replacen(old, new, 1)
            };
            written.push(new);
        }
        (text != original).then_some(text)
    }
}

/// What an Approval's request proposes of the File Change it gates, still to be read against the
/// file it changes.
#[derive(Clone, Debug)]
pub(super) struct ProposedEdit {
    change: FileChange,
    /// The file the File Change's row records, as the Server reaches it.
    recorded: PathBuf,
    /// The file the request names, as the Server reaches it: the CLI writes the file it resolved a
    /// relative path to, which the row may still name as Claude first wrote it.
    requested: PathBuf,
    edit: Edit,
}

impl ProposedEdit {
    /// What the `can_use_tool` request of `tool` with `input` proposes for the File Change
    /// recording it, which records `change`. A request whose edit this cannot read proposes
    /// nothing.
    pub(super) fn of(
        tool: EditTool,
        input: &Value,
        change: &FileChange,
        execution_directory: &Path,
    ) -> Option<Self> {
        Some(Self {
            recorded: execution_directory.join(changed_path(change)?),
            requested: execution_directory.join(tool.path(input)?),
            change: change.clone(),
            edit: Edit::requested(tool, input)?,
        })
    }

    /// The diff proposed, read with `read` off the Server's own threads and given up on after
    /// `timeout`, so a slow file holds up nothing past it.
    pub(super) async fn diffs(
        self,
        timeout: Duration,
        read: SourceReader,
    ) -> Option<Vec<ReportedFileDiff>> {
        within(timeout, move || self.diffs_now(read.as_ref())).await
    }

    /// The diff proposed, reading the file with `read` as it stands now. A created file's diff is
    /// the text the edit puts there, read from nowhere. A request naming another file than the row
    /// records — as one a hook rewrote may — proposes nothing.
    fn diffs_now(
        self,
        read: &(dyn Fn(&Path) -> Option<String> + Send + Sync),
    ) -> Option<Vec<ReportedFileDiff>> {
        if !same_file(&self.recorded, &self.requested) {
            return None;
        }
        let body = match &self.change {
            FileChange::Add { .. } => {
                ReportedDiffBody::WholeText(self.edit.created_text()?.to_owned())
            }
            FileChange::Update { moved_to: None, .. } => {
                let original = read(&self.requested)?;
                ReportedDiffBody::Hunks(hunks(&original, &self.edit.applied_to(&original)?)?)
            }
            _ => return None,
        };
        Some(vec![ReportedFileDiff {
            change: self.change,
            body,
        }])
    }
}

/// What a tool's result — the `tool_use_result` of the message echoing an edit's tool result —
/// reports of the File Change recording `change`, read once, still to be turned into its diffs.
#[derive(Clone, Debug)]
pub(super) struct ReportedEdit {
    change: FileChange,
    /// Whether the result says the tool created the file or updated it, where it says, as a
    /// Write's does.
    kind: Option<ReportedKind>,
    /// The edit the result says was made: an Edit's replacements, MultiEdit's, or the text a
    /// Write wrote.
    edit: Option<Edit>,
    /// The file as Claude found it, where the result holds it.
    original: Option<String>,
    /// Claude's own hunks, as unified diff text.
    claudes_hunks: Option<String>,
    /// Whether the change was held for the machine's owner to review rather than written, which
    /// leaves the file as it was.
    held_for_review: bool,
}

/// What a result says its tool did to the file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReportedKind {
    Create,
    Update,
}

impl ReportedEdit {
    /// What `result` reports of the File Change recording `change`. A result that is no object,
    /// as a refused use's message is, reports nothing.
    pub(super) fn of(change: &FileChange, result: &Value) -> Option<Self> {
        result.as_object()?;
        let text = |field: &str| result.get(field).and_then(Value::as_str);
        let edit = match Replacement::read(result, &REPORTED) {
            Some(only) => Some(Edit::Replace(vec![only])),
            None => match result.get("edits") {
                Some(edits) => Replacement::each_of(edits).map(Edit::Replace),
                None => text("content").map(|text| Edit::Write(text.to_owned())),
            },
        };
        Some(Self {
            change: change.clone(),
            kind: match text("type") {
                Some("create") => Some(ReportedKind::Create),
                Some("update") => Some(ReportedKind::Update),
                _ => None,
            },
            edit,
            original: text("originalFile").map(str::to_owned),
            claudes_hunks: result.get("structuredPatch").and_then(structured_hunks),
            held_for_review: result.get("staged").and_then(Value::as_bool) == Some(true),
        })
    }

    /// Whether the result says the change was held for the machine's owner to review rather than
    /// written, which leaves the file as it was: a change not made.
    pub(super) fn held_for_review(&self) -> bool {
        self.held_for_review
    }

    /// The diffs reported, built off the Server's own threads and given up on after `timeout`, in
    /// which case Claude's own hunks stand.
    pub(super) async fn diffs(self, timeout: Duration) -> Option<Vec<ReportedFileDiff>> {
        let fallback = self.clone();
        match within(timeout, move || Some(self.diffs_now(true))).await {
            Some(diffs) => diffs,
            None => fallback.diffs_now(false),
        }
    }

    /// The diffs reported: a created file's whole text, or Claude's own hunks, which give way to
    /// the edit made again where `make_again` and the two agree but for the tabs Claude's write as
    /// spaces. Which it is the row decides. A result saying it did the other kind of change — a
    /// file created where the row records one updated, or the other way about, as another writer
    /// racing Claude could make — reports nothing.
    fn diffs_now(&self, make_again: bool) -> Option<Vec<ReportedFileDiff>> {
        let body = match (&self.change, self.kind) {
            (FileChange::Add { .. }, None | Some(ReportedKind::Create)) => {
                ReportedDiffBody::WholeText(self.edit.as_ref()?.created_text()?.to_owned())
            }
            (FileChange::Update { moved_to: None, .. }, None | Some(ReportedKind::Update)) => {
                let claudes = self.claudes_hunks.clone()?;
                let made_again = make_again
                    .then(|| self.made_again())
                    .flatten()
                    .filter(|hunks| as_claude_draws_them(hunks) == claudes);
                ReportedDiffBody::Hunks(made_again.unwrap_or(claudes))
            }
            _ => return None,
        };
        Some(vec![ReportedFileDiff {
            change: self.change.clone(),
            body,
        }])
    }

    /// The hunks of the edit the result reports, made again on the original file it holds.
    fn made_again(&self) -> Option<String> {
        let original = self
            .original
            .as_deref()
            .filter(|original| original.len() as u64 <= MAX_SOURCE_BYTES)?;
        hunks(original, &self.edit.as_ref()?.applied_to(original)?)
    }
}

/// Runs `work` on a thread kept for blocking work, and gives up on it after `timeout`.
async fn within<T: Send + 'static>(
    timeout: Duration,
    work: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    tokio::time::timeout(timeout, tokio::task::spawn_blocking(work))
        .await
        .ok()?
        .ok()?
}

/// The file a File Change of Claude's names: the one it updates in place, or creates.
fn changed_path(change: &FileChange) -> Option<&Path> {
    match change {
        FileChange::Add { path }
        | FileChange::Update {
            path,
            moved_to: None,
        } => Some(path),
        _ => None,
    }
}

/// Whether `one` and `other` name the same file: as written, or once each is resolved through the
/// links in the directories above it, as the CLI resolves a path before it asks.
fn same_file(one: &Path, other: &Path) -> bool {
    one == other
        || resolved(one)
            .zip(resolved(other))
            .is_some_and(|(one, other)| one == other)
}

/// `path` with its directory resolved, so a file not yet there is named as one would be.
fn resolved(path: &Path) -> Option<PathBuf> {
    Some(
        dunce::canonicalize(path.parent()?)
            .ok()?
            .join(path.file_name()?),
    )
}

/// The text of the file at `path` as Claude reads one to edit it: each CRLF read as one newline,
/// and a byte-order mark kept as the start of its first line. `None` for one that is not a regular
/// file — looked at before it is opened, since opening a FIFO waits on a writer — that cannot be
/// read, that is not UTF-8, or that holds more than [`MAX_SOURCE_BYTES`].
///
/// On Windows the standard library calls anything a file that is neither a directory nor a link,
/// so a device or a named pipe that opens passes for one, and reading it may wait as a FIFO's does.
/// So a path that names one by its text is refused before anything is touched: see
/// [`names_a_windows_device`]. A device reached any other way, through a link or a junction into
/// the device namespace, or a share that stalls, is not told apart, and holds up only the thread
/// it is read on: the Approval goes ahead without its diff once [`DIFF_WORK_TIMEOUT`] passes.
pub(super) fn read_source(path: &Path) -> Option<String> {
    #[cfg(windows)]
    if path.to_str().is_none_or(names_a_windows_device) {
        return None;
    }
    let regular =
        |metadata: std::fs::Metadata| metadata.is_file() && metadata.len() <= MAX_SOURCE_BYTES;
    if !regular(std::fs::metadata(path).ok()?) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    if !regular(file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    // A file that grew since its length was read is cut at one byte past the limit, and refused.
    file.take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SOURCE_BYTES {
        return None;
    }
    Some(String::from_utf8(bytes).ok()?.replace("\r\n", "\n"))
}

/// Whether `path`, as Windows reads one, names a device rather than a file by its text alone: a path
/// in the device namespace (`\\.\`), a verbatim (`\\?\`) or NT (`\??\`) path that names
/// neither a drive nor a share, or a file named as a DOS device is (`CON`, `PRN`, `AUX`, `NUL`,
/// `CONIN$`, `CONOUT$`, `COM` and `LPT` with a digit), with or without an extension, which a path
/// that is not verbatim opens the device by. Read on Windows alone, and tested everywhere.
#[cfg(any(windows, test))]
fn names_a_windows_device(path: &str) -> bool {
    let path = path.replace('/', "\\");
    if path.starts_with("\\\\.\\") {
        return true;
    }
    if let Some(rest) = path
        .strip_prefix("\\\\?\\")
        .or_else(|| path.strip_prefix("\\??\\"))
    {
        let drive = matches!(rest.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
        let share = rest
            .get(..4)
            .is_some_and(|start| start.eq_ignore_ascii_case("UNC\\"));
        return !drive && !share;
    }
    let name = path.rsplit('\\').next().unwrap_or_default();
    let stem = name
        .split(['.', ':'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|number| {
            matches!(
                number,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
            ) || matches!(number, "\u{b9}" | "\u{b2}" | "\u{b3}")
        })
    };
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT")
}

/// The hunks taking `old` to `new`, line by line with three lines of context, a line ending only
/// at a newline, as unified diff text with no header: each range written with its length, as
/// Claude writes its own, and a range of no lines starting at the line before it. `None` where the
/// two do not differ.
fn hunks(old: &str, new: &str) -> Option<String> {
    let old = old.split_inclusive('\n').collect::<Vec<_>>();
    let new = new.split_inclusive('\n').collect::<Vec<_>>();
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .timeout(DIFF_DEADLINE)
        .diff_slices(&old, &new);
    let mut text = String::new();
    for group in diff.grouped_ops(CONTEXT_LINES) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            continue;
        };
        let old_range = first.old_range().start..last.old_range().end;
        let new_range = first.new_range().start..last.new_range().end;
        text.push_str(&hunk_header(
            old_range.start + 1,
            old_range.len(),
            new_range.start + 1,
            new_range.len(),
        ));
        for op in &group {
            for change in diff.iter_changes(op) {
                text.push(match change.tag() {
                    ChangeTag::Equal => ' ',
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                });
                let line = change.value();
                text.push_str(line);
                if !line.ends_with('\n') {
                    text.push_str("\n\\ No newline at end of file\n");
                }
            }
        }
    }
    (!text.is_empty()).then_some(text)
}

/// `hunks` as Claude's own hunks draw them for a terminal: each tab that leads a line's text
/// written as two spaces.
///
/// The CLI's own conversion, `/^\t+/gm` over each hunk line, also takes tabs after a lone `\r`, a
/// U+2028 or a U+2029 within the line, where this takes only those at its start. Such a line
/// then differs here from Claude's own hunks, which therefore stand: the comparison errs towards
/// keeping what Claude wrote.
fn as_claude_draws_them(hunks: &str) -> String {
    let mut drawn = String::with_capacity(hunks.len());
    for line in hunks.split_inclusive('\n') {
        let mut chars = line.chars();
        match chars.next() {
            Some(sign @ (' ' | '-' | '+')) => {
                drawn.push(sign);
                let text = chars.as_str();
                let rest = text.trim_start_matches('\t');
                drawn.push_str(&"  ".repeat(text.len() - rest.len()));
                drawn.push_str(rest);
            }
            _ => drawn.push_str(line),
        }
    }
    drawn
}

/// A hunk's `@@` line, for a hunk spanning `old_length` lines of the old file from line
/// `old_start` and `new_length` of the new from `new_start`. A range of no lines names the line
/// before it, as unified diff writes one.
fn hunk_header(old_start: usize, old_length: usize, new_start: usize, new_length: usize) -> String {
    let start = |start: usize, length: usize| {
        if length == 0 {
            start.saturating_sub(1)
        } else {
            start
        }
    };
    format!(
        "@@ -{},{old_length} +{},{new_length} @@\n",
        start(old_start, old_length),
        start(new_start, new_length),
    )
}

/// Claude's own `structuredPatch` as unified diff text: each hunk's ranges, as Claude writes them
/// once it formats a patch, and its lines. `None` for no hunk, or one in another shape.
fn structured_hunks(patch: &Value) -> Option<String> {
    let mut text = String::new();
    for hunk in patch.as_array()? {
        let [old_start, old_length, new_start, new_length] = STRUCTURED_HUNK_FIELDS
            .map(|field| hunk.get(field).and_then(Value::as_u64))
            .map(|value| value.and_then(|value| usize::try_from(value).ok()));
        text.push_str(&hunk_header(
            old_start?,
            old_length?,
            new_start?,
            new_length?,
        ));
        for line in hunk.get("lines")?.as_array()? {
            text.push_str(line.as_str()?);
            text.push('\n');
        }
    }
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests;
