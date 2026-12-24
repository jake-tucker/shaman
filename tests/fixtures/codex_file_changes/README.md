# Codex's reports of File Changes

Each `<name>.jsonl` is what Codex's app-server writes on its stdout over one
Turn, a JSON-RPC message a line. `crates/shaman-server/src/provider/codex/projection/file_change_diff_tests.rs`
runs every one through Shaman's Codex adapter and compares what it keeps of
each File Change's diffs with `<name>.expected.json`: by the `fileChange`
item's id, the File Change's events in order (`started`, `proposed` and
`settled`), each set of diffs it proposed in turn, how it settled
(`completed`, `failed` or `interrupted`), and the diffs reported as it
settled. A Turn whose items hold no File Change expects `{}`. The shape is
the one every Provider's fixtures of File Change diffs share, in
`crates/shaman-server/src/file_diffs/fixtures.rs`.

None of the files here is a capture. They were written from Codex's source at
the reference this repository pins (`references/codex` at `33ffb6f9`):
`FileUpdateChange` and `PatchChangeKind` in
`codex-rs/app-server-protocol/src/protocol/v2/item.rs`, `convert_patch_changes`
in `codex-rs/app-server-protocol/src/protocol/item_builders.rs`, and the
file-change cases of `codex-rs/app-server/tests/suite/v2/turn_start.rs`. The
order of the messages was read from source too: `item/fileChange/patchUpdated`
comes of the model's argument deltas as it writes the patch
(`codex-rs/core/src/tools/handlers/apply_patch.rs`), so it arrives before the
tool runs and its `item/started`. A
capture from a live Codex can be dropped in beside them as a new pair of
files; the test reads every `.jsonl` it finds, and lines that are no
notification, such as responses and requests, are passed over.
