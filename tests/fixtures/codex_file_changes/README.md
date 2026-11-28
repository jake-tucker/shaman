# Codex's reports of File Changes

Each `<name>.jsonl` is what Codex's app-server writes on its stdout over one
Turn, a JSON-RPC message a line. `src/provider/codex/projection/file_change_diff_tests.rs`
runs every one through Shaman's Codex adapter and compares what it keeps of
each File Change's diffs with `<name>.expected.json`: by the `fileChange`
item's id, the diffs it proposed, how it settled (`completed`, `failed` or
`interrupted`), and the diffs reported as it settled. A Turn whose items hold
no File Change expects `{}`.

None of the files here is a capture. They were written from Codex's source at
the reference this repository pins (`references/codex` at `33ffb6f9`):
`FileUpdateChange` and `PatchChangeKind` in
`codex-rs/app-server-protocol/src/protocol/v2/item.rs`, `convert_patch_changes`
in `codex-rs/app-server-protocol/src/protocol/item_builders.rs`, and the
file-change cases of `codex-rs/app-server/tests/suite/v2/turn_start.rs`. A
capture from a live Codex can be dropped in beside them as a new pair of
files; the test reads every `.jsonl` it finds, and lines that are no
notification, such as responses and requests, are passed over.
