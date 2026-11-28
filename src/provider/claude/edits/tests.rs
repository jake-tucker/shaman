use std::path::PathBuf;

use serde_json::json;

use super::*;

fn update(path: impl Into<PathBuf>) -> FileChange {
    FileChange::Update {
        path: path.into(),
        moved_to: None,
    }
}

fn added(path: impl Into<PathBuf>) -> FileChange {
    FileChange::Add { path: path.into() }
}

fn edit(old: &str, new: &str) -> Value {
    json!({"file_path": "notes.txt", "old_string": old, "new_string": new})
}

/// The diff a use of `tool` with `input` proposes for `notes.txt` holding `original`, made in a
/// directory of its own.
fn proposed(original: &[u8], tool: EditTool, input: &Value) -> Option<Vec<ReportedFileDiff>> {
    let directory = tempfile::tempdir().expect("make a directory");
    std::fs::write(directory.path().join("notes.txt"), original).expect("write the file");
    ProposedEdit::of(tool, input, &update("notes.txt"), directory.path())?.diffs_now(&read_source)
}

fn hunks_of(reported: Option<Vec<ReportedFileDiff>>) -> Option<String> {
    match reported?.as_slice() {
        [
            ReportedFileDiff {
                body: ReportedDiffBody::Hunks(hunks),
                ..
            },
        ] => Some(hunks.clone()),
        other => panic!("one file's hunks, got {other:?}"),
    }
}

fn whole_text(change: FileChange, text: &str) -> Option<Vec<ReportedFileDiff>> {
    Some(vec![ReportedFileDiff {
        change,
        body: ReportedDiffBody::WholeText(text.to_owned()),
    }])
}

const TEN: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";

#[test]
fn an_edit_is_found_in_the_untouched_file_and_given_three_lines_of_context() {
    assert_eq!(
        hunks_of(proposed(
            TEN.as_bytes(),
            EditTool::Edit,
            &edit("six", "SIX")
        ))
        .as_deref(),
        Some("@@ -3,7 +3,7 @@\n three\n four\n five\n-six\n+SIX\n seven\n eight\n nine\n")
    );
}

#[test]
fn a_string_found_more_than_once_is_replaced_only_where_every_place_is_asked() {
    let twice = b"a\nb\na\n";
    assert_eq!(proposed(twice, EditTool::Edit, &edit("a", "c")), None);
    let mut all = edit("a", "c");
    all["replace_all"] = json!(true);
    assert_eq!(
        hunks_of(proposed(twice, EditTool::Edit, &all)).as_deref(),
        Some("@@ -1,3 +1,3 @@\n-a\n+c\n b\n-a\n+c\n")
    );
}

#[test]
fn a_string_not_in_the_file_or_a_file_not_there_proposes_nothing() {
    assert_eq!(
        proposed(TEN.as_bytes(), EditTool::Edit, &edit("eleven", "x")),
        None
    );
    let directory = tempfile::tempdir().expect("make a directory");
    let missing = ProposedEdit::of(
        EditTool::Edit,
        &edit("a", "b"),
        &update("notes.txt"),
        directory.path(),
    )
    .expect("the request proposes an edit");
    assert_eq!(missing.clone().diffs_now(&read_source), None);
    // A directory where the file should be is not read.
    std::fs::create_dir(directory.path().join("notes.txt")).expect("make a directory");
    assert_eq!(missing.diffs_now(&read_source), None);
}

/// A FIFO where the file should be is never opened, since opening one waits on a writer.
#[cfg(unix)]
#[test]
fn a_fifo_where_the_file_should_be_is_refused_without_waiting_on_it() {
    let directory = tempfile::tempdir().expect("make a directory");
    let fifo = directory.path().join("notes.txt");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo made the FIFO");
    let (sent, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || sent.send(read_source(&fifo)));
    assert_eq!(
        read.recv_timeout(Duration::from_secs(5)),
        Ok(None),
        "the read refuses the FIFO at once"
    );
}

#[test]
fn a_file_not_utf8_or_too_large_proposes_nothing() {
    assert_eq!(
        proposed(b"caf\xe9\n", EditTool::Edit, &edit("caf", "x")),
        None
    );
    let lines = usize::try_from(MAX_SOURCE_BYTES).expect("the limit fits") / 2;
    let mut large = "x\n".repeat(lines);
    large.push_str("last\n");
    assert_eq!(
        proposed(large.as_bytes(), EditTool::Edit, &edit("last", "x")),
        None
    );
    let mut fits = "x\n".repeat(lines - 3);
    fits.push_str("last\n");
    assert!(fits.len() as u64 <= MAX_SOURCE_BYTES);
    assert!(proposed(fits.as_bytes(), EditTool::Edit, &edit("last", "y")).is_some());
}

/// As 2.1.322 reads a file it edits: CRLF as one newline, and the mark kept on its first line,
/// where its own hunks show it.
#[test]
fn a_file_is_read_as_claude_reads_one_with_crlf_as_newlines_and_its_mark_kept() {
    assert_eq!(
        hunks_of(proposed(
            b"alpha\r\nbeta\r\ngamma\r\n",
            EditTool::Edit,
            &edit("beta", "BETA")
        ))
        .as_deref(),
        Some("@@ -1,3 +1,3 @@\n alpha\n-beta\n+BETA\n gamma\n")
    );
    assert_eq!(
        hunks_of(proposed(
            "\u{feff}first\nsecond\nthird\n".as_bytes(),
            EditTool::Edit,
            &edit("first", "FIRST")
        ))
        .as_deref(),
        Some("@@ -1,3 +1,3 @@\n-\u{feff}first\n+\u{feff}FIRST\n second\n third\n")
    );
}

/// A line ends only at a newline, as Claude's does: a carriage return alone is part of its line.
#[test]
fn a_lone_carriage_return_does_not_end_a_line() {
    assert_eq!(
        hunks_of(proposed(b"a\rb\nc\n", EditTool::Edit, &edit("c", "d"))).as_deref(),
        Some("@@ -1,2 +1,2 @@\n a\rb\n-c\n+d\n")
    );
}

#[test]
fn an_empty_replacement_takes_its_lines_newline_with_it() {
    assert_eq!(
        hunks_of(proposed(b"a\nb\nc\n", EditTool::Edit, &edit("b", ""))).as_deref(),
        Some("@@ -1,3 +1,2 @@\n a\n-b\n c\n")
    );
}

#[test]
fn a_missing_final_newline_is_marked() {
    assert_eq!(
        hunks_of(proposed(b"a\nb", EditTool::Edit, &edit("b", "c"))).as_deref(),
        Some(
            "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n"
        )
    );
}

#[test]
fn a_multi_edit_is_made_in_order_and_refused_where_claude_would_refuse_it() {
    let edits = |edits: Value| json!({"file_path": "notes.txt", "edits": edits});
    assert_eq!(
        proposed(
            b"a\nb\nc\n",
            EditTool::Edit,
            &edits(json!([
                {"old_string": "a", "new_string": "x"},
                {"old_string": "x", "new_string": "y"},
            ]))
        ),
        None,
        "an edit of what an earlier one wrote is refused"
    );
    assert_eq!(
        hunks_of(proposed(
            b"a\nb\nc\n",
            EditTool::Edit,
            &edits(json!([
                {"old_string": "a", "new_string": "x"},
                {"old_string": "c", "new_string": "z"},
            ]))
        ))
        .as_deref(),
        Some("@@ -1,3 +1,3 @@\n-a\n+x\n b\n-c\n+z\n")
    );
}

#[test]
fn a_write_creating_a_file_is_its_text_and_one_over_a_file_is_hunks_against_it() {
    let directory = tempfile::tempdir().expect("make a directory");
    let write = json!({"file_path": "notes.txt", "content": "first\nsecond\n"});
    let created = ProposedEdit::of(
        EditTool::Write,
        &write,
        &added("notes.txt"),
        directory.path(),
    )
    .expect("a Write proposes its text");
    assert_eq!(
        created.diffs_now(&read_source),
        whole_text(added("notes.txt"), "first\nsecond\n")
    );
    assert_eq!(
        hunks_of(proposed(
            b"old one\nold two\nold three\n",
            EditTool::Write,
            &write
        ))
        .as_deref(),
        Some("@@ -1,3 +1,2 @@\n-old one\n-old two\n-old three\n+first\n+second\n")
    );
}

/// As 2.1.322 writes over a file that begins with a mark: the text written keeps it, so its first
/// line is no change.
#[test]
fn a_write_over_a_file_beginning_with_a_mark_keeps_it() {
    let write = json!({"file_path": "notes.txt", "content": "old a\nnew b\n"});
    assert_eq!(
        hunks_of(proposed(
            "\u{feff}old a\nold b\n".as_bytes(),
            EditTool::Write,
            &write
        ))
        .as_deref(),
        Some("@@ -1,2 +1,2 @@\n \u{feff}old a\n-old b\n+new b\n")
    );
}

#[test]
fn an_edit_replacing_nothing_in_a_file_not_there_creates_it() {
    let directory = tempfile::tempdir().expect("make a directory");
    let creating = edit("", "fresh\n");
    let change = EditTool::Edit
        .change(&creating, directory.path())
        .expect("the edit names a file");
    assert_eq!(change, added("notes.txt"));
    assert_eq!(
        ProposedEdit::of(EditTool::Edit, &creating, &change, directory.path())
            .expect("the request proposes an edit")
            .diffs_now(&read_source),
        whole_text(added("notes.txt"), "fresh\n")
    );
    std::fs::write(directory.path().join("notes.txt"), "").expect("write the file");
    assert_eq!(
        EditTool::Edit.change(&creating, directory.path()),
        Some(update("notes.txt")),
        "an edit of a file there updates it"
    );
}

#[test]
fn a_request_naming_another_file_or_a_notebook_proposes_nothing() {
    let directory = tempfile::tempdir().expect("make a directory");
    std::fs::write(directory.path().join("notes.txt"), "a\n").expect("write the file");
    std::fs::write(directory.path().join("other.txt"), "a\n").expect("write the file");
    let elsewhere = json!({"file_path": "other.txt", "old_string": "a", "new_string": "b"});
    let proposal = ProposedEdit::of(
        EditTool::Edit,
        &elsewhere,
        &update("notes.txt"),
        directory.path(),
    )
    .expect("the request reads");
    assert_eq!(proposal.diffs_now(&read_source), None);
    let notebook = json!({"notebook_path": "a.ipynb", "new_source": "x"});
    assert!(
        ProposedEdit::of(
            EditTool::NotebookEdit,
            &notebook,
            &update("a.ipynb"),
            directory.path()
        )
        .is_none()
    );
}

/// As 2.1.322 asks of an edit naming a relative path: its request names the file resolved, through
/// the links above it, while the row still names it as Claude wrote it.
#[cfg(unix)]
#[test]
fn a_request_naming_the_rows_file_resolved_proposes_for_it() {
    let directory = tempfile::tempdir().expect("make a directory");
    let real = directory.path().join("real");
    std::fs::create_dir(&real).expect("make a directory");
    std::fs::write(real.join("rel.txt"), "x\nz\n").expect("write the file");
    let linked = directory.path().join("linked");
    std::os::unix::fs::symlink(&real, &linked).expect("link the directory");
    let resolved = dunce::canonicalize(&real).expect("resolve").join("rel.txt");
    let input = json!({"file_path": resolved, "old_string": "x", "new_string": "y"});
    assert_eq!(
        hunks_of(
            ProposedEdit::of(EditTool::Edit, &input, &update("rel.txt"), &linked)
                .expect("the request proposes an edit")
                .diffs_now(&read_source)
        )
        .as_deref(),
        Some("@@ -1,2 +1,2 @@\n-x\n+y\n z\n")
    );
}

/// A rooted path, as this platform roots one.
#[cfg(windows)]
const ROOT: &str = r"C:\work";
#[cfg(not(windows))]
const ROOT: &str = "/work";

#[test]
fn a_rooted_path_is_read_where_it_names_and_a_relative_one_where_claude_works() {
    let rooted = PathBuf::from(ROOT).join("notes.txt");
    let input = json!({"file_path": rooted, "old_string": "a", "new_string": "b"});
    let proposal = ProposedEdit::of(
        EditTool::Edit,
        &input,
        &update(&rooted),
        Path::new("elsewhere"),
    )
    .expect("the request proposes an edit");
    assert_eq!(proposal.requested, rooted);
    let relative = ProposedEdit::of(
        EditTool::Edit,
        &edit("a", "b"),
        &update("notes.txt"),
        &rooted,
    )
    .expect("the request proposes an edit");
    assert_eq!(relative.requested, rooted.join("notes.txt"));
}

#[tokio::test]
async fn work_that_does_not_finish_in_time_gives_nothing() {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let given_up = within(Duration::from_millis(10), move || {
        held.recv().ok();
        Some(())
    })
    .await;
    assert_eq!(given_up, None);
    release.send(()).ok();
    assert_eq!(
        within(Duration::from_secs(5), || Some(7)).await,
        Some(7),
        "work finished in time is had"
    );
}

fn completed(change: &FileChange, result: &Value) -> Option<Vec<ReportedFileDiff>> {
    ReportedEdit::of(change, result)?.diffs_now(true)
}

#[test]
fn a_completion_made_again_keeps_the_tabs_claudes_own_hunks_write_as_spaces() {
    // As 2.1.322 reports an Edit of a tab-indented file.
    let result = json!({
        "filePath": "/work/tabs.go",
        "oldString": "\t\ttwo()",
        "newString": "\t\tthree()",
        "originalFile": "func main() {\n\tif ok {\n\t\tone()\n\t\ttwo()\n\t}\n}\n",
        "structuredPatch": [{"oldStart": 1, "oldLines": 6, "newStart": 1, "newLines": 6,
            "lines": [" func main() {", "   if ok {", "     one()", "-    two()", "+    three()", "   }", " }"]}],
        "userModified": false,
        "replaceAll": false,
    });
    assert_eq!(
        hunks_of(completed(&update("tabs.go"), &result)).as_deref(),
        Some(
            "@@ -1,6 +1,6 @@\n func main() {\n \tif ok {\n \t\tone()\n-\t\ttwo()\n+\t\tthree()\n \t}\n }\n"
        )
    );
}

/// As 2.1.322 reports an Edit whose string it found by evening out the file's curly quotes: the
/// strings are the file's old one and the request's new one, while it wrote the new one with the
/// file's quotes put back, which only its own hunks say.
#[test]
fn a_completion_whose_strings_are_not_what_claude_wrote_is_claudes_own_hunks() {
    let result = json!({
        "filePath": "/work/quotes.txt",
        "oldString": "say \u{201c}hi\u{201d}",
        "newString": "say \"bye\"",
        "originalFile": "say \u{201c}hi\u{201d}\n",
        "structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
            "lines": ["-say \u{201c}hi\u{201d}", "+say \u{201c}bye\u{201d}"]}],
        "userModified": false,
        "replaceAll": false,
    });
    assert_eq!(
        hunks_of(completed(&update("quotes.txt"), &result)).as_deref(),
        Some("@@ -1,1 +1,1 @@\n-say \u{201c}hi\u{201d}\n+say \u{201c}bye\u{201d}\n")
    );
}

#[test]
fn a_completion_is_claudes_own_hunks_wherever_the_two_differ_but_for_tabs() {
    // The same edit, its hunk aligned another way than the Server's diff aligns it.
    let result = json!({
        "oldString": "b", "newString": "B", "originalFile": "a\nb\nc\n",
        "structuredPatch": [{"oldStart": 1, "oldLines": 3, "newStart": 1, "newLines": 3,
            "lines": ["-a", "-b", "+a", "+B", " c"]}],
    });
    assert_eq!(
        hunks_of(completed(&update("a.txt"), &result)).as_deref(),
        Some("@@ -1,3 +1,3 @@\n-a\n-b\n+a\n+B\n c\n")
    );
    // A range of no lines names the line before it, as Claude writes one.
    let emptied = json!({"structuredPatch": [
        {"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 0, "lines": ["-gone"]}
    ]});
    assert_eq!(
        hunks_of(completed(&update("a.txt"), &emptied)).as_deref(),
        Some("@@ -1,1 +0,0 @@\n-gone\n")
    );
    // Given up on, the edit made again is never had.
    let tabs = json!({
        "oldString": "\tb", "newString": "\tB", "originalFile": "\tb\n",
        "structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
            "lines": ["-  b", "+  B"]}],
    });
    assert_eq!(
        hunks_of(
            ReportedEdit::of(&update("a.txt"), &tabs)
                .expect("a result")
                .diffs_now(false)
        )
        .as_deref(),
        Some("@@ -1,1 +1,1 @@\n-  b\n+  B\n")
    );
}

#[test]
fn a_completion_without_claudes_own_hunks_reports_nothing() {
    let result = json!({"oldString": "b", "newString": "B", "originalFile": "a\nb\n"});
    assert_eq!(completed(&update("a.txt"), &result), None);
    assert_eq!(
        completed(&update("a.txt"), &json!({"structuredPatch": []})),
        None
    );
}

#[test]
fn a_completion_creating_a_file_is_its_text_and_a_refusal_reports_nothing() {
    let created = json!({"type": "create", "filePath": "/work/created.txt",
        "content": "red\ngreen\nblue\n", "structuredPatch": [], "originalFile": null});
    assert_eq!(
        completed(&added("created.txt"), &created),
        whole_text(added("created.txt"), "red\ngreen\nblue\n")
    );
    let edit_created = json!({"oldString": "", "newString": "fresh\n", "originalFile": "",
        "structuredPatch": [{"oldStart": 1, "oldLines": 0, "newStart": 1, "newLines": 1,
            "lines": ["+fresh"]}]});
    assert_eq!(
        completed(&added("fresh.txt"), &edit_created),
        whole_text(added("fresh.txt"), "fresh\n")
    );
    assert!(
        ReportedEdit::of(
            &update("a.txt"),
            &json!("Error: User declined the tool request")
        )
        .is_none()
    );
}

#[test]
fn a_completion_of_another_kind_of_change_than_its_row_reports_nothing() {
    let created = json!({"type": "create", "content": "a\n", "structuredPatch": []});
    assert_eq!(completed(&update("a.txt"), &created), None);
    let updated = json!({"type": "update", "content": "b\n", "originalFile": "a\n",
        "structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
            "lines": ["-a", "+b"]}]});
    assert_eq!(completed(&added("a.txt"), &updated), None);
}

#[test]
fn a_write_over_a_file_completes_as_hunks_against_what_it_held() {
    let result = json!({"type": "update", "filePath": "/work/overwrite.txt",
        "content": "first\nsecond\n",
        "structuredPatch": [{"oldStart": 1, "oldLines": 3, "newStart": 1, "newLines": 2,
            "lines": ["-old one", "-old two", "-old three", "+first", "+second"]}],
        "originalFile": "old one\nold two\nold three\n"});
    assert_eq!(
        hunks_of(completed(&update("overwrite.txt"), &result)).as_deref(),
        Some("@@ -1,3 +1,2 @@\n-old one\n-old two\n-old three\n+first\n+second\n")
    );
}

#[test]
fn a_result_held_for_review_is_told() {
    let held = |result: Value| {
        ReportedEdit::of(&update("a.txt"), &result)
            .expect("a result")
            .held_for_review()
    };
    assert!(held(json!({"staged": true})));
    assert!(!held(json!({"staged": false})));
    assert!(!held(json!({})));
}

/// As the 2.1.322 bundle writes over a file: the mark is put back only on text that is not empty,
/// so a Write of nothing empties the file.
#[test]
fn a_write_of_nothing_over_a_file_beginning_with_a_mark_empties_it() {
    let write = json!({"file_path": "notes.txt", "content": ""});
    assert_eq!(
        hunks_of(proposed("\u{feff}a\n".as_bytes(), EditTool::Write, &write)).as_deref(),
        Some("@@ -1,1 +0,0 @@\n-\u{feff}a\n")
    );
}

/// An Edit replacing nothing in a blank file that is there updates it, as its row records, and
/// completes with its hunks.
#[test]
fn a_completion_replacing_nothing_in_a_blank_file_is_its_hunks() {
    let result = json!({"oldString": "", "newString": "x\n", "originalFile": "",
        "structuredPatch": [{"oldStart": 1, "oldLines": 0, "newStart": 1, "newLines": 1,
            "lines": ["+x"]}]});
    assert_eq!(
        hunks_of(completed(&update("blank.txt"), &result)).as_deref(),
        Some("@@ -0,0 +1,1 @@\n+x\n")
    );
}

/// Read over the path's text alone, so it is held on every platform though only Windows reads it.
#[test]
fn a_path_naming_a_windows_device_is_told_by_its_text() {
    for device in [
        r"\\.\pipe\claude",
        "//./COM1",
        r"\\?\pipe\claude",
        r"\\?\GLOBALROOT\Device\Null",
        r"\??\pipe\claude",
        r"C:\work\nul.txt",
        r"C:\work\CON",
        r"C:\work\com1",
        r"C:\work\Lpt9.log",
        r"C:\work\aux .c",
        r"C:\work\conout$",
        "C:/work/prn:stream",
        "C:\\work\\com\u{b9}",
        "nul",
    ] {
        assert!(names_a_windows_device(device), "{device} names a device");
    }
    for file in [
        r"\\?\C:\work\nul.txt",
        r"\\?\UNC\server\share\notes.txt",
        r"\??\C:\work\notes.txt",
        r"\\server\share\notes.txt",
        r"C:\work\notes.txt",
        r"C:\work\console.txt",
        r"C:\work\com10",
        r"C:\work\lpt",
        "C:/work/auxiliary.rs",
        "notes.txt",
    ] {
        assert!(!names_a_windows_device(file), "{file} names a file");
    }
}
