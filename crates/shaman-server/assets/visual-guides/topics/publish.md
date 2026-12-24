# Publication, placement, and export (`publish_visual`, `export_visual`)

Publishing commits a checked preview permanently to the session so readers on desktop, terminal, and paired machines (iOS visual support pending) can view, revisit, and export it even after restarts, session moves, source deletions, or future library upgrades.

## Publishing with `publish_visual`
- Pass three required fields:
  - `preview_id`: the session-scoped identifier from a successful `preview_visual` call in the current session and turn.
  - `title`: a concise human-readable title (up to **160** characters).
  - `description`: a meaningful plain-text alternative (at least **12** characters, multiple words, distinct from `title`, up to **2,000** characters) summarising what the visual shows and its key takeaways for screen readers, text-only terminals, and static fallbacks.
- `publish_visual` commits the exact previewed HTML bytes, captured images, pinned library assets, measurements, and primary still preview—it never rereads any file from disk.
- Publications are **immutable**: to revise a visual, run a new `preview_visual` and call `publish_visual` again, which creates a fresh `visual_id` and leaves earlier publications intact for comparison.

## Placing visuals in your message
- `publish_visual` returns a `visual_id` and a labelled Markdown reference of the form `[Title](shaman-visual://<visual_id>)`.
- Place that reference on its own line between the paragraphs that explain it so readers see the visual in context without jumping around.
- You may publish multiple visuals in one turn and reuse a session's `shaman-visual://<visual_id>` reference in later messages of the same session. References never grant access across sessions.
- If a turn settles, fails, or is interrupted with a published visual whose reference was not placed in the visible answer, Shaman displays it automatically below the answer in publication order without duplicating already-placed visuals.

## Exporting standalone HTML with `export_visual`
- At the user's request, call `export_visual` with a session-owned `visual_id` (works even if HTML visual authoring is later disabled).
- `export_visual` packages one offline standalone `.html` file containing the authored document, bound images, pinned libraries, fonts, licence notices, and sandboxed wrapper inside Shaman-managed storage, leaving the session unchanged.
- It returns `prepared_path` (the file in Shaman-managed storage), `download_path` (an authenticated download reference the reader can use directly over the existing connection), `suggested_filename`, `visual_uri`, and `byte_length`.
- The Broker never writes directly to an arbitrary destination path: if the user asked to save the exported HTML inside their project, copy from `prepared_path` using your provider's normal file tools under ordinary permissions.
- Readers can also save HTML, view source, or capture a live PNG directly from Shaman's UI controls.
