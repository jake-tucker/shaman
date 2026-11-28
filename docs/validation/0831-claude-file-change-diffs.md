# What Claude reports of an Edit and a Write, before and after it writes (#831)

Captured against Claude Code **2.1.322** (Homebrew cask, signed in with a claude.ai account), in
two runs: one on 2026-11-28 and one on 2026-11-29, after review. The Model was `haiku`, which ran
as `claude-haiku-5-5`. Three stream-json processes each worked in a directory under a fresh
`mktemp -d`, launched with Shaman's own flags:

```
claude --print --input-format stream-json --output-format stream-json --verbose
  --include-partial-messages --permission-mode default --permission-prompt-tool stdio
  --strict-mcp-config --no-session-persistence --setting-sources "" --tools Read,Edit,Write
  --model haiku
```

**Driver:** a Python script, not committed. It wrote each Prompt in Shaman's envelope, waited for
the `result`, and answered every `can_use_tool` request as Shaman's Approvals do. For an Edit or a
Write it sent `{"behavior":"allow","updatedInput":…}` or `{"behavior":"deny","message":"User
declined the tool request","interrupt":false}`, as the case asked. Anything else it allowed.

**Cases:** one Turn each, asking for exactly one change.

1. An Edit of `six` to `SIX` in a ten-line `notes.txt`, approved.
2. A Write of a new `created.txt`, approved.
3. An Edit of `nine` to `NINE` in `notes.txt`, declined.
4. A Write of a new `declined.txt`, declined.
5. A Write over the three lines of an existing `overwrite.txt`, approved.
6. In the second process, an Edit of a tab-indented `tabs.go`, approved.
7. In the second process, an Edit of a CRLF `crlf.txt`, approved.
8. In the third process, an Edit of `say "hi"` to `say "bye"`, with straight quotes, in a
   `quotes.txt` holding `say “hi”` with curly ones, approved.
9. In the third process, an Edit near line 1 of a `bom.txt` beginning with a byte-order mark,
   approved.
10. In the third process, a Write over a `bomwrite.txt` beginning with a byte-order mark, its
    first line kept, approved.
11. In the third process, an Edit asked to name its file by the relative path `rel.txt`,
    approved.
12. In the third process, an Edit with `replace_all` of two `a` lines of `repeat.txt`, approved.
13. In the third process, an Edit of a CRLF `crlf.txt`, declined.

**Cost:** $0.0060 over the thirteen Turns.

The raw streams are kept, scrubbed and cut a Turn a file, as the fixtures in
`tests/fixtures/claude_file_changes`. Their README says what was scrubbed.

## Findings

### Before the write: the Approval's request

Each Edit and Write streamed its `tool_use` block and closed it, and only then came its
`can_use_tool`. Its `input` was the block's input, with an absolute path:

```json
{"subtype": "can_use_tool", "tool_name": "Edit", "display_name": "Edit",
 "input": {"file_path": "<scratch>/work/notes.txt", "old_string": "six",
           "new_string": "SIX", "replace_all": false},
 "description": "notes.txt",
 "permission_suggestions": [{"type": "setMode", "mode": "acceptEdits", "destination": "session"}],
 "tool_use_id": "toolu_…"}
```

A Write's input was `{"file_path": …, "content": "red\ngreen\nblue\n"}`, for a new file and for an
existing one alike. Nothing in the request gives a line number or a place in the file. The file
was untouched until the answer went back: case 1's `notes.txt` was unchanged when the request
came, and case 3's never changed.

In case 1 the model edited a file it had never read. 2.1.322 allowed it, and its result says
`"contentNotInModelContext": true`. In cases 5 to 7 it read the file first; in cases 8 to 13 it was
told not to, and did not.

### A relative path

In case 11 the block's input named `rel.txt`, as asked. The `can_use_tool` request named the same
file by its absolute path, resolved through the links above it: under macOS's `/private/var`, where
the directory the CLI launched in was named under `/var`. The result's `filePath` was `rel.txt`
again. So a row opened from the block names the file one way and the request another, and the
Server compares the two only once each is resolved.

### After the write: the result

The message echoing an Edit's tool result carried a `tool_use_result` beside it:

```json
{"filePath": "<scratch>/work/notes.txt", "oldString": "six", "newString": "SIX",
 "originalFile": "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n",
 "structuredPatch": [{"oldStart": 3, "oldLines": 7, "newStart": 3, "newLines": 7,
   "lines": [" three", " four", " five", "-six", "+SIX", " seven", " eight", " nine"]}],
 "userModified": false, "replaceAll": false, "contentNotInModelContext": true}
```

A created file's was `{"type": "create", "filePath": …, "content": "red\ngreen\nblue\n",
"structuredPatch": [], "originalFile": null, "userModified": false}`. A Write over a file came as
`"type": "update"`, with the new `content`, the `originalFile` and a `structuredPatch` of the
change. A declined use's was the bare string `"Error: User declined the tool request"`, beside an
`is_error` tool result saying the same. Case 12's `replace_all` gave both places in one hunk, as
asked.

### The result's hunks are drawn for a terminal

`structuredPatch` writes each tab that leads a line as two spaces. Case 6's file held
`\t\ttwo()`, and the result's own hunk reads:

```json
"lines": [" func main() {", "   if ok {", "     one()", "-    two()", "+    three()", "   }", " }"]
```

The file on disk kept its tabs. The CLI's bundle shows why: the patch for a tool result is built
with `convertTabs: true`, which puts two spaces for each leading tab.

### The result's strings are not always what was written

In case 8 the request's `old_string` was `say "hi"`, which the file does not hold. Claude found it
anyway and wrote the file with its curly quotes kept: `say “bye”`. The result said:

```json
{"oldString": "say “hi”", "newString": "say \"bye\"", "originalFile": "say “hi”\n",
 "structuredPatch": [{"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
   "lines": ["-say “hi”", "+say “bye”"]}], …}
```

`oldString` is the string as found, but `newString` is the request's. The bundle keeps the string
it wrote apart, as `appliedNewString`, and never puts it in the result. Only `structuredPatch` says
what was written. An edit made again from the result's strings would show `+say "bye"`, which the
file never held.

So on completion Shaman keeps Claude's own hunks. It makes the edit again from `originalFile` and
the strings, and uses what it built only where that is Claude's hunks once each leading tab is
written as two spaces. That gives a tab-indented file its tabs back and changes nothing else
(ADR-0085, amended for this).

### A CRLF file, and a byte-order mark

Case 7's file held `alpha\r\nbeta\r\ngamma\r\n`. The Read's result, the `originalFile` and the
hunks all gave it as `alpha\nbeta\ngamma\n`, and the file on disk kept its CRLFs after the Edit.
Case 13's request for the same file was declined, and the file was untouched.

A byte-order mark is kept. Case 9's `originalFile` began with `﻿`, and its hunk read
`-﻿first` and `+﻿FIRST`. In case 10 the Write's input had no mark, but the result's
`content` began with one, and its hunk left the first line as context: ` ﻿old a`. The file on
disk began with the mark after both. Shaman reads a file the same way to build the diff before the
write: each CRLF as one newline, and the mark kept, put back on a Write's text where the file had
one. So in every case but 8, the two diffs agree.

### How Claude makes an Edit (from the 2.1.322 bundle)

Shaman makes the edit again as the CLI does:

- Each replacement is made in order.
- A string must be found exactly once unless `replace_all` is true. Otherwise the CLI refuses
  with "Found N matches of the string to replace…".
- An empty `new_string` takes the newline after its string with it, where the string ends without
  one.
- A string within what an earlier replacement wrote is refused, as is an edit that changes
  nothing.
- An empty `old_string` writes a file that holds only blanks anew.
- A string not found as written is looked for again with its curly quotes evened out, and with its
  `\uXXXX` escapes swapped for their characters or the other way about. The new string is then
  written in the file's own form. Shaman does not do this. Such an edit has no diff before it is
  made, as in case 8, and its completion is Claude's own hunks.

### What Shaman reads from this

The captures were run through the adapter by
`src/provider/claude/projection/file_change_diff_tests.rs`, as a Session reads its CLI. For every
case the File Change opened, a diff was proposed but in case 8, the Approval named the File Change's
row, and the change settled, in that order:

- **Cases 1, 5, 6, 7, 9, 10, 11 and 12, approved.** The diff built from the untouched file before
  the write was byte for byte the one kept after it, so the Server keeps it at revision 1. Case 1
  gave `@@ -3,7 +3,7 @@` with three lines of context, as Claude's own hunk does. Case 6 kept its
  tabs. Cases 9 and 10 kept the mark on line 1, and case 10 left that line unchanged. Case 11's row
  names `rel.txt`, as the block did, and its proposal was made all the same.
- **Case 2, approved.** The diff proposed was the Write's text, all additions under `---
  /dev/null`. The completion's `create` gave the same.
- **Case 8, approved.** No diff was proposed, since the file does not hold the request's string as
  written. The completion kept Claude's own hunk, `+say “bye”`.
- **Cases 3, 4 and 13, declined.** Each settled failed and kept the diff it proposed. The result's
  error string reports no diff.
- **No string found.** Case 1's capture was replayed against a `notes.txt` that does not hold
  `six`. The Approval was offered with no diff, the change went ahead, and its completion's diff
  was kept.
- **A read that does not finish.** Case 1's capture was replayed with a reader that never
  finishes, and the projection gives up on it after 20 ms. The Approval was offered with no diff,
  and the change completed with its diff.

### Not seen live

- MultiEdit, which is no tool of 2.1.322: the name survives only in its permission rules.
- NotebookEdit, which the runs' `--tools` left out.
- An Edit with an empty `old_string` creating a file.
- A result with `staged: true`, which the bundle says is "held for the machine owner to review
  instead of written; the file is unchanged". It is given to a write of a settings file.
- A subagent's edit.
- A string found by swapping `\uXXXX` escapes.
- A file with no final newline, and a lone carriage return within a line. Both are handled as
  the bundle's diff reads them: the last line marked `\ No newline at end of file`, and a line
  ending only at a newline.
- A result whose hunks are `[]` for an update, as the bundle gives where the file passes about
  10 MiB, or where the original was too large to include. Such a completion reports no diff and
  keeps what was proposed.
- The completion's diff given up on: building it is given two seconds off the stream's thread,
  after which Claude's own hunks stand unchanged.
- A Write over a CRLF file. Read from the bundle and not seen: the Write tool writes its text with
  LF line endings whatever the file had, so every line ending changes to LF, and neither Claude's
  hunks nor the Server's show it, since both read the old file with each CRLF as one newline.
  That falls under ADR-0085's "where a Provider misreports, so does the diff".
- Shaman itself end to end. The look was a Python driver's capture, replayed through the adapter;
  the scripted Claude that drives a whole Server in `tests/claude_integration` is no live CLI.
