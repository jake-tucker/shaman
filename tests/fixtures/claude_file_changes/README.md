# Claude's reports of File Changes

Each `<name>.jsonl` is one Turn of a Claude Code CLI driven over stream-json as Shaman drives
it, one JSON message a line. A line the CLI wrote on its stdout stands as it wrote it. A line
Shaman wrote to its stdin stands as `{"stdin": …}`: the Prompt beginning the Turn, and each
answer to an Approval. `<name>.files.json`, where there is one, names the files of the
workspace as they stood when the Turn began, by name, with what each held.

`crates/shaman-server/src/provider/claude/projection/file_change_diff_tests.rs` makes a workspace holding those
files, runs every line through the stream a Claude Session's events come from, and compares
what it keeps of each File Change's diffs with `<name>.expected.json`. That file is keyed by the
tool use the File Change records. It gives the File Change's events in order: `started`,
`proposed` where the Server built a diff before the write, `approval` where an Approval names
the File Change's row, and `settled`. Then it gives each set of diffs proposed, how the change
settled (`completed`, `failed` or `interrupted`), and the diffs reported as it settled. The
shape is the one every Provider's fixtures of File Change diffs share, in
`crates/shaman-server/src/file_diffs/fixtures.rs`.

These are captures, from Claude Code **2.1.322** (Homebrew cask), with the Model `haiku`, which
ran `claude-haiku-5-5`. Three processes each worked in a scratch directory made by `mktemp -d`,
launched with Shaman's own flags (`--print`, stream-json both ways, `--verbose`,
`--include-partial-messages`, `--permission-mode default`, `--permission-prompt-tool stdio`),
and with `--strict-mcp-config --no-session-persistence --setting-sources "" --tools
Read,Edit,Write` to keep the runs small. A driver approved or declined each Approval as its
fixture's name says. `docs/validation/0831-claude-file-change-diffs.md` records what was seen.

- On 2026-11-28: `edit_approved`, `write_created_approved`, `edit_declined`, `write_declined`
  and `write_over_a_file_approved`, in one process, and `edit_of_a_tab_indented_file` and
  `edit_of_a_crlf_file` in another.
- On 2026-11-29: `edit_found_by_evening_out_quotes`, `edit_of_a_file_beginning_with_a_mark`,
  `write_over_a_file_beginning_with_a_mark`, `edit_naming_a_relative_path`,
  `edit_replacing_every_place` and `edit_of_a_crlf_file_declined`, in one process.

Each capture was cut at the Prompts, a Turn a file, and then scrubbed of what named the machine
it ran on:

- The scratch directory's path is `{workspace}` wherever it stood, under `/var` and under
  `/private/var` alike. The test writes its own workspace's path there, as each platform roots
  one, escaped once more where it stands inside JSON text such as a tool's streamed input.
- A tool's input streams in pieces that split its path, so each block's pieces were joined and
  scrubbed. The whole input now stands in the block's first `input_json_delta`, and the pieces
  after it are empty.
- Each `system/init` has its lists of skills, slash commands, agents and plugins emptied, its
  `memory_paths` emptied and its `messaging_socket_path` removed.

Nothing else was changed. The identifiers left in are the ones the CLI and the API mint for
each run: the conversation's `session_id`, each message's `uuid` and `msg_…` id, each request's
`req_…` id and each tool use's `toolu_…` id, all random, beside each message's timestamp and the
run's costs. None names the machine, its user or the account. A later capture can be dropped in
beside these as a new set of files; the test reads every `.jsonl` it finds.
