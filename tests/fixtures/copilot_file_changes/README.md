# Copilot's reports of File Changes

Each `<name>.jsonl` is a sequence of `SessionEvent` messages from GitHub Copilot CLI **1.0.114**
(driven through `copilot-sdk` 2.0.1 as Shaman drives it), one JSON object a line.
`crates/shaman-server/src/provider/copilot/projection/file_change_diff_tests.rs` runs every one through Shaman's
Copilot projection and compares what it keeps of each File Change's diffs with
`<name>.expected.json`, keyed by the `toolCallId` the File Change records. It gives the File
Change's events in order (`started`, `proposed` and `settled`), each set of diffs proposed in
turn, how it settled (`completed`, `failed` or `interrupted`), and the diffs reported as it
settled. The shape is the one every Provider's fixtures of File Change diffs share, in
`crates/shaman-server/src/file_diffs/fixtures.rs`.

The captures were recorded on 2026-11-27 in `probe/790-copilot-write-reports` against Copilot CLI
1.0.114 on macOS:

- `edit_and_create_ask_once.jsonl` (`claude-haiku-4.5`): `create` and `edit` calls with permission
  requests and uncut completions, including a non-UTF-8 file (`latin1.txt`) and a file outside
  the working directory (`{workspace}/outside/outside.txt`).
- `apply_patch_multi_file_ask_once.jsonl` (`gpt-5.6-luna`): `apply_patch` calls, including a
  six-file call (`notes.txt`, `config.toml`, `added.txt`, `old.txt`, `blob.bin`, `big.txt`) whose
  six permission requests carry every file's whole diff while its completion arrives cut short
  with `[Truncated — …]`.
- `create_large_cut_after_request.jsonl` (`claude-haiku-4.5`): a 420-line `create` whose
  permission request carries the whole 23 KiB diff while its completion arrives cut short.
- `cut_completions_unasked.jsonl` (`gpt-5.6-luna`): writes executed without permission requests,
  covering a four-file uncut completion, a three-file cut completion (no diff, no counts), a
  single-file uncut completion (19.7 KiB), and a single-file cut completion (21.7 KiB: counts from
  telemetry, no diff, no reason).
- `edit_declined.jsonl`: the first `edit` call from `edit_and_create_ask_once.jsonl` declined so
  `tool.execution_complete` reports `success: false`, verifying a declined change keeps its
  proposed diff.

Each capture was scrubbed of machine-specific paths:

- The scratch directory holding `work/` and `outside/` is `{workspace}`. The test creates
  `work/` inside its own temporary directory and runs the projection with `execution_directory`
  set to `{workspace}/work`.
- Any temporary file path named in a `[Truncated — …]` closing line is rewritten to
  `{workspace}/temp-tool-output.txt`.
- Probe-driver metadata lines (`_probe`) and timing annotations (`_elapsed_ms`) were removed.
