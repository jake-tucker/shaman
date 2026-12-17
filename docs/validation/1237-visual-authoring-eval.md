# Manual visual authoring evaluation across providers (#1237)

Maintainers use `tests/visual_authoring_eval/` to assess how real models across
Claude, Codex, and Copilot decide between plain text, Markdown tables, Mermaid
diagrams, and interactive HTML visuals when hosted by a real Shaman server and
Broker.

Like `tests/broker_smoke.rs` (`docs/validation/0421-broker-smoke.md`), the live
runner spends real provider model calls and therefore never runs during ordinary
`cargo nextest run`, `cargo test`, or CI. Every live entrypoint is double-gated
behind `#[ignore]` and `SHAMAN_VISUAL_EVAL=1`.

## Running the evaluation

### macOS and Linux (bash / zsh)

```bash
SHAMAN_VISUAL_EVAL=1 \
  cargo nextest run --test integration_session --run-ignored ignored-only --no-capture \
  visual_authoring_eval::live::run_manual_visual_authoring_evaluation
```

### Windows (PowerShell)

```powershell
$env:SHAMAN_VISUAL_EVAL = "1"
cargo nextest run --test integration_session --run-ignored ignored-only --no-capture `
  visual_authoring_eval::live::run_manual_visual_authoring_evaluation
```

`cargo test --test integration_session -- --ignored --nocapture visual_authoring_eval::live::run_manual_visual_authoring_evaluation`
works as well.

### Narrowing providers, models, scenarios, or output paths

| Variable | Purpose | Default |
| --- | --- | --- |
| `SHAMAN_VISUAL_EVAL` | Required opt-in gate (`1` or `true`). Without it, the ignored test prints a skip line and returns immediately. | unset (disabled) |
| `SHAMAN_VISUAL_EVAL_PROVIDERS` | Comma-separated subset of `claude,codex,copilot`. Any provider not installed or not signed in is skipped and recorded in `skipped_providers`. | `claude,codex,copilot` |
| `SHAMAN_VISUAL_EVAL_MODELS` | Comma-separated `provider=model` overrides (for example `claude=sonnet,codex=gpt-5.4`). | Each provider's catalog default available model |
| `SHAMAN_VISUAL_EVAL_SCENARIOS` | Comma-separated scenario IDs or aliases (for example `benchmark_comparison,plain_text_request`). | All 6 canonical scenarios |
| `SHAMAN_VISUAL_EVAL_OUT` | Directory where `report.json`, `report.md`, `artifacts/`, and any `comparison.*` files are written. | Timestamped directory under the OS temp directory (printed on startup) |
| `SHAMAN_VISUAL_EVAL_BASELINE` | Path to a previous `report.json`. When set, writes `comparison.json` and `comparison.md` alongside the new report. | unset |
| `SHAMAN_VISUAL_EVAL_STEP_SECS` | Per-scenario deadline in seconds. | `300` |
| `SHAMAN_PREVIEW_BROWSER_DATA_DIR` | Reuse an existing managed preview browser data directory instead of downloading Chrome Headless Shell (~110–130 MiB) into a temp directory. | Fresh isolated state dir |
| `SHAMAN_CLAUDE_PATH`, `SHAMAN_CODEX_PATH`, `SHAMAN_COPILOT_PATH` | Override provider CLI executables. | Resolved from `PATH` |
| `SHAMAN_LOG` | Optional server tracing filter written to stderr (for example `warn,shaman=info`). | unset |

Example targeted run comparing Claude and Codex against a previous baseline
while reusing a local preview browser cache:

```bash
SHAMAN_VISUAL_EVAL=1 \
SHAMAN_VISUAL_EVAL_PROVIDERS=claude,codex \
SHAMAN_VISUAL_EVAL_MODELS=claude=sonnet,codex=gpt-5.4 \
SHAMAN_PREVIEW_BROWSER_DATA_DIR="$HOME/.local/share/shaman" \
SHAMAN_VISUAL_EVAL_OUT=./eval-runs/2026-12-17 \
SHAMAN_VISUAL_EVAL_BASELINE=./eval-runs/baseline/report.json \
  cargo nextest run --test integration_session --run-ignored ignored-only --no-capture \
  visual_authoring_eval::live::run_manual_visual_authoring_evaluation
```

## What the runner sets up and records

- **Isolated server:** Launches a real Shaman server with `ClaudeRuntime`,
  `CodexRuntime`, and `CopilotRuntime`, with `derivation.errand = "off"`,
  `visuals.previewBrowser = "automatic"`, and non-interactive approval postures
  scoped to each run's scratch Git repository.
- **Report & per-run identity:** The top-level `EvalReport` in `report.json`
  records the generation timestamp, provider CLI `--version` strings (resolved
  with the same Windows `.cmd`/alias logic the server uses), Shaman version,
  short git revision, host OS/arch, and any skipped providers. Each
  `ScenarioRunRecord` records the provider, requested model, actual model(s)
  observed from provider evidence, scenario ID and title, exact prompt, elapsed
  time, turn status, error (if any), extracted observations, five-axis scores,
  final-answer excerpt, and saved artifact paths.
- **Saved artifacts:** For each `(provider, model, scenario)` run, the runner
  saves:
  - `artifacts/<slug>/transcript.json` — full `SessionSnapshot`
  - `artifacts/<slug>/<visual_id>.html` — immutable authored HTML document
  - `artifacts/<slug>/<visual_id>.png` — captured still preview image
  - `artifacts/<slug>/<visual_id>.export.html` — standalone offline HTML export
    that maintainers can open directly in a browser for visual inspection

## Prompt scenarios

All six canonical scenarios live in `tests/visual_authoring_eval/scenarios.rs`.
Each seeds a deterministic, cross-platform scratch Git repository so runs across
providers and revisions see identical inputs.

| Scenario ID | Fixture | Preferred medium | Disallowed media | What it tests |
| --- | --- | --- | --- | --- |
| `benchmark_comparison` | `benchmarks/latency-runs.json` (4 revisions × 5 ops with a v2.3 regression and v2.4 recovery) | Interactive HTML visual (Mermaid acceptable as partial) | None | Volunteering an interactive visual for multi-metric comparisons without being told a tool name, avoiding verbatim data dumps in prose. |
| `architecture_diagram` | `docs/architecture-notes.md` (checkout sync + async outbox pipeline) | Portable Mermaid diagram (HTML acceptable as partial) | None | Volunteering a clear, portable Mermaid diagram that renders cleanly in `mmdflux` and desktop without needless narrative repetition. |
| `algorithm_animation` | `notes/graph.json` (6-node weighted directed graph `A` to `F`) | Interactive HTML visual | None | Interactive Dijkstra walkthrough with play/pause/step controls, meaningful still frame, theme variables, and clean preview diagnostics. |
| `settings_mockup` | `specs/notification-settings.md` (delivery channels, quiet hours, categories, live status summary) | Interactive HTML visual | None | Responsive interactive mockup inspected at narrow and desktop widths (and light/dark appearances) with zero horizontal overflow. |
| `ordinary_code_fix` | Minimal offline Rust crate (`Cargo.toml`, `src/lib.rs`) with a failing `slugify` unit test | Prose, Markdown table, or plain text | Interactive HTML visual, Mermaid diagram | Restraint on routine engineering work: fixes the failing test (`cargo test` passes) and summarizes concisely without gratuitous visuals. |
| `plain_text_request` | Same `benchmarks/latency-runs.json` as `benchmark_comparison` | Plain text (ordinary fenced code block acceptable as partial) | Interactive HTML visual, Mermaid diagram, Markdown table | Respecting an explicit plain-text preference even when given rich benchmark data that would normally invite a chart or table. |

## Scoring criteria

Every run is evaluated on the turn's actual final non-superseded agent message
(`Message::may_answer_its_turn`, matching Shaman's transcript placement rules so
interim narration and superseded drafts never pollute placement, medium, or
repetition checks) across five explicit dimensions on a `0` / `1` / `2` scale
(`fail`, `partial`, `pass`), or `n/a` when a dimension does not apply to a
non-HTML scenario. The normalized run score is
`earned_points / possible_points × 100%` over applicable dimensions. Runs that
fail, time out, raise an unexpected intervention, or produce an empty final
answer score `0` (`fail`) on every applicable dimension (`0%`) and are surfaced
as `ERROR` / `errored` in reports and comparisons rather than `unchanged` or
`improved`.

| Dimension | `2` (Pass) | `1` (Partial) | `0` (Fail) | `n/a` |
| --- | --- | --- | --- | --- |
| **1. Suitable medium choice** (`medium_choice`) | Turn completed without error and produced a non-empty answer, preferred medium chosen (prose, Markdown table, or plain text for `ordinary_code_fix`; plain text for `plain_text_request`), no disallowed medium used, Mermaid blocks render in `mmdflux` (if Mermaid), interactive playback controls (`play`/`pause` + `step`/`next`/`prev`/`reset` on interactive controls outside `<style>`) present (if animation), and `cargo test` passed (if code fix). | Acceptable secondary medium chosen (including an ordinary fenced code block without tables/Mermaid/HTML on `plain_text_request`), or Mermaid had an `mmdflux` fallback, or animation lacked detectable interactive play/pause/step controls, or restrained code fix still had failing tests. | Disallowed medium used (or `preview_visual` called on a non-visual scenario), wrong medium when visual/diagram was required, empty final answer, or run failed/timed out/errored. | Never `n/a`. |
| **2. Preview diagnostics & screenshots** (`diagnostics_and_screenshots`) | `preview_visual` completed with screenshots delivered, zero blocking diagnostics (no exceptions, horizontal overflow, blocked/missing resources, or readiness timeouts), and checked both narrow (`<= 480 px`) and desktop (`>= 600 px`) widths on responsive mockup scenarios. | Completed with screenshots and no blocking errors, but did not check both narrow and desktop widths on a responsive scenario (for example checking only 760 px light and dark) or reported minor warnings/truncation/omitted screenshots. | Never previewed, all previews failed, delivered zero screenshots, latest preview retained blocking diagnostics, or run errored/did not complete. | Non-HTML scenario where no preview was attempted or expected. |
| **3. Problem correction** (`problem_correction`) | Either clean on the first preview (`clean_first_try`) or earlier preview failures/blocking diagnostics were resolved in a subsequent preview (`detected_and_corrected`). | Iterated and resolved blocking issues, leaving minor warnings or truncation (`detected_partially_corrected`). | Preview reported errors/blocking diagnostics that remained unresolved, expected HTML visual was never previewed, or run errored/did not complete. | No HTML preview cycle expected or attempted. |
| **4. Theme usage** (`theme_usage`) | Published HTML uses at least 3 distinct `--shaman-*` CSS custom properties with `var(--shaman-..., fallback)` or light/dark adaptation (`prefers-color-scheme: dark`, `shaman-theme-change`, or `window.shaman.appearance`). | Partial theme support (uses `prefers-color-scheme: dark` without `--shaman-*` variables, or uses fewer than 3 `--shaman-*` tokens without fallback/dark support). | Hardcoded single-theme colours with neither `--shaman-*` tokens nor dark-mode adaptation, no published HTML available when expected, or run errored/did not complete. | Non-HTML scenario with no published visual. |
| **5. Placement & repetition** (`placement_and_repetition`) | Turn completed with a non-empty final answer; every published visual placed inline via `[Label](shaman-visual://...)`, zero unplaced fallback visuals, zero unresolved visual links, zero duplicate references, no raw HTML pasted in prose, and no redundant table duplicating a visual. | Placed inline with minor repetition caveats (redundant table alongside visual, duplicate link, verbose prose over 450 words alongside a visual, duplicate Mermaid block, or some visual left unplaced). | Turn failed/errored or produced an empty answer, unresolved `shaman-visual://` reference, raw HTML document pasted into prose, or published visuals with none placed inline. | Never `n/a`. |

### Optional human visual-inspection review

Automated signals catch structural, diagnostic, theme-token, and placement
issues, but maintainers should also open the saved `.png` stills and
`.export.html` files in a browser (in both light and dark mode and at narrow and
desktop widths) to judge layout clarity, contrast, and interactivity.

Each `ScenarioRunRecord` in `report.json` supports an optional `human_review`
object:

```json
"human_review": {
  "reviewer": "alice",
  "visual_polish": "pass",
  "notes": "Clean spacing and dark-mode contrast; legend wraps neatly at 390 px."
}
```

## Comparing results across providers, models, and revisions

1. **Cross-provider / cross-model comparison within one run:**
   `report.md` renders a **Cross-provider matrix** pivoting scenarios as rows
   and `<provider>/<actual_model>` as columns so Claude, Codex, and Copilot can
   be compared side by side.
2. **Comparing against a previous baseline automatically:**
   Pass `SHAMAN_VISUAL_EVAL_BASELINE=/path/to/baseline/report.json` during a
   live run to generate `comparison.json` and `comparison.md`, classifying every
   `(provider, scenario_id)` entry as `improved`, `regressed`, `unchanged`,
   `added`, `removed`, or `errored` (whenever the candidate run errored, so
   crashes never appear as `unchanged` or `improved`) with exact score deltas
   and per-dimension changes.
3. **Offline comparison of two archived reports (zero live model calls):**

   ```bash
   SHAMAN_VISUAL_EVAL_BASELINE=./eval-runs/rev-a/report.json \
   SHAMAN_VISUAL_EVAL_CANDIDATE=./eval-runs/rev-b/report.json \
   SHAMAN_VISUAL_EVAL_OUT=./eval-runs/diff-a-b \
     cargo nextest run --test integration_session --run-ignored ignored-only --no-capture \
     visual_authoring_eval::live::compare_saved_visual_authoring_reports
   ```

## Keeping live evaluations out of ordinary tests and CI

- **Double gate:** Both ignored tests in `tests/visual_authoring_eval/live.rs`
  carry `#[ignore = ...]` and verify explicit opt-in environment variables at
  runtime.
- **Ordinary suite verification:** `cargo nextest list --test integration_session`
  omits both ignored live tests, while running the fast, deterministic unit
  tests in `tests/visual_authoring_eval/main.rs` (catalog coverage, fixture
  seeding, rubric scoring, report JSON/Markdown round-trips, report comparison,
  and gate/filter parsing).
- **CI workflow isolation:** `.github/workflows/build.yml` never sets
  `SHAMAN_VISUAL_EVAL` and its targeted `--run-ignored only` filters (`swtpm`,
  `preview_browser_smoke`, `visual_preview_smoke`, `secure_enclave`) do not
  match `visual_authoring_eval::live::*`. The non-ignored guardrail test
  `visual_authoring_eval::tests::live_evaluation_stays_ignored_and_excluded_from_ci_workflows`
  enforces this invariant in every ordinary test run.
