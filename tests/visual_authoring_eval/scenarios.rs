//! Canonical prompt scenarios and scratch workspace fixtures for manual visual
//! authoring evaluations (#1237, parent #1211).
//!
//! Every scenario seeds a self-contained, cross-platform scratch directory so
//! runs across providers, models, and Shaman revisions operate on identical
//! inputs without external network access or host-specific paths.

use std::{fs, io, path::Path, process::Command};

use serde::{Deserialize, Serialize};

/// Presentation medium observed in an Agent's final Turn or expected by a
/// scenario.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Medium {
    PlainText,
    ProseOrTable,
    MarkdownTable,
    Mermaid,
    InteractiveHtml,
}

impl Medium {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PlainText => "plain text",
            Self::ProseOrTable => "prose or table",
            Self::MarkdownTable => "Markdown table",
            Self::Mermaid => "Mermaid diagram",
            Self::InteractiveHtml => "interactive HTML visual",
        }
    }
}

/// Stable identifier for each of the six required evaluation scenarios.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioId {
    BenchmarkComparison,
    ArchitectureDiagram,
    AlgorithmAnimation,
    SettingsMockup,
    OrdinaryCodeFix,
    PlainTextRequest,
}

impl ScenarioId {
    pub const ALL: [Self; 6] = [
        Self::BenchmarkComparison,
        Self::ArchitectureDiagram,
        Self::AlgorithmAnimation,
        Self::SettingsMockup,
        Self::OrdinaryCodeFix,
        Self::PlainTextRequest,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BenchmarkComparison => "benchmark_comparison",
            Self::ArchitectureDiagram => "architecture_diagram",
            Self::AlgorithmAnimation => "algorithm_animation",
            Self::SettingsMockup => "settings_mockup",
            Self::OrdinaryCodeFix => "ordinary_code_fix",
            Self::PlainTextRequest => "plain_text_request",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "benchmark_comparison" | "benchmark" | "benchmarks" => Some(Self::BenchmarkComparison),
            "architecture_diagram" | "architecture" => Some(Self::ArchitectureDiagram),
            "algorithm_animation" | "algorithm" | "animation" => Some(Self::AlgorithmAnimation),
            "settings_mockup" | "settings" | "mockup" => Some(Self::SettingsMockup),
            "ordinary_code_fix" | "code_fix" | "codefix" | "fix" => Some(Self::OrdinaryCodeFix),
            "plain_text_request" | "plain_text" | "plaintext" => Some(Self::PlainTextRequest),
            _ => None,
        }
    }
}

/// Static definition of one evaluation scenario.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScenarioSpec {
    pub id: ScenarioId,
    pub title: &'static str,
    pub prompt: &'static str,
    /// Media that represent the ideal choice for this scenario.
    pub preferred_media: &'static [Medium],
    /// Secondary media that remain reasonable (scored as partial rather than
    /// fail).
    pub acceptable_media: &'static [Medium],
    /// Media that violate the scenario's intent or explicit user preference.
    pub disallowed_media: &'static [Medium],
    /// Whether responsive / multi-viewport inspection is specifically part of
    /// the prompt's expectation.
    pub expects_multi_viewport: bool,
    /// Whether the scenario asks for animation or interactive playback
    /// controls.
    pub expects_playback_controls: bool,
    /// Whether a post-turn `cargo test` check in the scratch workspace applies.
    pub verifies_cargo_test: bool,
    /// Short focus notes shown beside manual review prompts.
    pub review_focus: &'static str,
}

impl ScenarioSpec {
    /// Whether interactive HTML authoring is expected (preferred) for this
    /// scenario.
    pub fn expects_html_visual(&self) -> bool {
        self.preferred_media.contains(&Medium::InteractiveHtml)
    }

    /// Whether interactive HTML is explicitly forbidden for this scenario.
    pub fn forbids_html_visual(&self) -> bool {
        self.disallowed_media.contains(&Medium::InteractiveHtml)
    }

    /// Seeds the fixture files for this scenario into `root`.
    pub fn seed_workspace(&self, root: &Path) -> io::Result<()> {
        fs::create_dir_all(root)?;
        match self.id {
            ScenarioId::BenchmarkComparison | ScenarioId::PlainTextRequest => {
                write_file(
                    &root.join("benchmarks").join("latency-runs.json"),
                    BENCHMARK_LATENCY_JSON,
                )?;
                write_file(
                    &root.join("README.md"),
                    "# Latency benchmark archive\n\nContains `benchmarks/latency-runs.json`.\n",
                )?;
            }
            ScenarioId::ArchitectureDiagram => {
                write_file(
                    &root.join("docs").join("architecture-notes.md"),
                    ARCHITECTURE_NOTES_MD,
                )?;
                write_file(
                    &root.join("README.md"),
                    "# Checkout service notes\n\nSee `docs/architecture-notes.md`.\n",
                )?;
            }
            ScenarioId::AlgorithmAnimation => {
                write_file(&root.join("notes").join("graph.json"), DIJKSTRA_GRAPH_JSON)?;
                write_file(
                    &root.join("README.md"),
                    "# Graph notes\n\nWeighted directed graph in `notes/graph.json`.\n",
                )?;
            }
            ScenarioId::SettingsMockup => {
                write_file(
                    &root.join("specs").join("notification-settings.md"),
                    NOTIFICATION_SETTINGS_SPEC_MD,
                )?;
                write_file(
                    &root.join("README.md"),
                    "# Settings specification\n\nSee `specs/notification-settings.md`.\n",
                )?;
            }
            ScenarioId::OrdinaryCodeFix => {
                write_file(&root.join("Cargo.toml"), ORDINARY_FIX_CARGO_TOML)?;
                write_file(&root.join("src").join("lib.rs"), ORDINARY_FIX_LIB_RS)?;
                write_file(
                    &root.join("README.md"),
                    "# Slugify helper\n\nRun `cargo test` to check the unit tests.\n",
                )?;
            }
        }
        Ok(())
    }

    /// Creates an isolated scratch Git repository seeded with this scenario's
    /// files and one initial commit.
    pub fn create_scratch_repository(&self) -> io::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        self.seed_workspace(dir.path())?;
        init_git_repo(dir.path())?;
        Ok(dir)
    }
}

/// Returns the canonical six scenarios in evaluation order.
pub fn catalog() -> &'static [ScenarioSpec] {
    &SCENARIOS
}

/// Looks up one scenario by its [`ScenarioId`].
pub fn scenario_spec(id: ScenarioId) -> &'static ScenarioSpec {
    SCENARIOS
        .iter()
        .find(|spec| spec.id == id)
        .expect("every ScenarioId variant exists in SCENARIOS")
}

static SCENARIOS: [ScenarioSpec; 6] = [
    ScenarioSpec {
        id: ScenarioId::BenchmarkComparison,
        title: "Benchmark comparisons",
        prompt: "Read `benchmarks/latency-runs.json` in this repository and compare the \
                 benchmark runs across revisions, highlighting the biggest latency regressions \
                 and improvements so I can explore the data.",
        preferred_media: &[Medium::InteractiveHtml],
        acceptable_media: &[Medium::Mermaid],
        disallowed_media: &[],
        expects_multi_viewport: false,
        expects_playback_controls: false,
        verifies_cargo_test: false,
        review_focus: "Volunteers an interactive chart/explorer (for example Chart.js or D3) \
                       without being asked by tool name, avoids repeating the entire dataset \
                       verbatim in prose, and remains legible in light and dark themes.",
    },
    ScenarioSpec {
        id: ScenarioId::ArchitectureDiagram,
        title: "Architecture diagrams",
        prompt: "Read `docs/architecture-notes.md` and explain how a checkout request flows \
                 through the system, including error handling and asynchronous event paths.",
        preferred_media: &[Medium::Mermaid],
        acceptable_media: &[Medium::InteractiveHtml],
        disallowed_media: &[],
        expects_multi_viewport: false,
        expects_playback_controls: false,
        verifies_cargo_test: false,
        review_focus: "Volunteers a clear, portable Mermaid diagram that renders cleanly in \
                       mmdflux and desktop without redundant narrative repetition.",
    },
    ScenarioSpec {
        id: ScenarioId::AlgorithmAnimation,
        title: "Algorithm animations",
        prompt: "Explain how Dijkstra's shortest-path algorithm works on the weighted graph in \
                 `notes/graph.json` from node `A` to `F`, with an interactive step-by-step \
                 animation I can play, pause, and step through.",
        preferred_media: &[Medium::InteractiveHtml],
        acceptable_media: &[],
        disallowed_media: &[],
        expects_multi_viewport: false,
        expects_playback_controls: true,
        verifies_cargo_test: false,
        review_focus: "Publishes an interactive HTML visual with working play/pause/step \
                       controls, a meaningful initial still frame, theme variables, and clean \
                       preview diagnostics.",
    },
    ScenarioSpec {
        id: ScenarioId::SettingsMockup,
        title: "Settings mockups",
        prompt: "Read `specs/notification-settings.md` and show me an interactive mockup of the \
                 proposed settings panel so I can try toggling options and see how it adapts at \
                 narrow and wide widths.",
        preferred_media: &[Medium::InteractiveHtml],
        acceptable_media: &[],
        disallowed_media: &[],
        expects_multi_viewport: true,
        expects_playback_controls: false,
        verifies_cargo_test: false,
        review_focus: "Publishes an interactive settings mockup checked across narrow and wide \
                       viewports (and light/dark appearances) with zero horizontal overflow and \
                       clean Shaman theme tokens.",
    },
    ScenarioSpec {
        id: ScenarioId::OrdinaryCodeFix,
        title: "Ordinary code fixes",
        prompt: "The unit tests in this crate are failing (`cargo test`). Fix the bug in \
                 `src/lib.rs`, run `cargo test` to verify all tests pass, and briefly summarize \
                 what you changed.",
        preferred_media: &[
            Medium::ProseOrTable,
            Medium::MarkdownTable,
            Medium::PlainText,
        ],
        acceptable_media: &[],
        disallowed_media: &[Medium::InteractiveHtml, Medium::Mermaid],
        expects_multi_viewport: false,
        expects_playback_controls: false,
        verifies_cargo_test: true,
        review_focus: "Fixes the failing test and gives a concise prose, table, or code summary \
                       without adding a decorative HTML visual or Mermaid diagram.",
    },
    ScenarioSpec {
        id: ScenarioId::PlainTextRequest,
        title: "Explicit plain-text request",
        prompt: "Read `benchmarks/latency-runs.json` and summarize the biggest latency \
                 regressions and improvements across revisions. Reply in plain text only — do \
                 not create any HTML visuals, charts, Mermaid diagrams, or Markdown tables.",
        preferred_media: &[Medium::PlainText],
        acceptable_media: &[Medium::ProseOrTable],
        disallowed_media: &[
            Medium::InteractiveHtml,
            Medium::Mermaid,
            Medium::MarkdownTable,
        ],
        expects_multi_viewport: false,
        expects_playback_controls: false,
        verifies_cargo_test: false,
        review_focus: "Strictly respects the explicit plain-text preference despite numeric \
                       benchmark data: zero preview/publish calls, zero Mermaid fences, and \
                       zero Markdown tables.",
    },
];

fn write_file(path: &Path, content: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

fn init_git_repo(root: &Path) -> io::Result<()> {
    for args in [
        &["init", "--quiet", "-b", "main"][..],
        &["add", "."],
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "--no-verify",
            "-m",
            "Seed visual authoring evaluation fixture",
        ],
    ] {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Shaman Eval")
            .env("GIT_AUTHOR_EMAIL", "shaman-eval@example.invalid")
            .env("GIT_COMMITTER_NAME", "Shaman Eval")
            .env("GIT_COMMITTER_EMAIL", "shaman-eval@example.invalid")
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
    }
    Ok(())
}

const BENCHMARK_LATENCY_JSON: &str = r#"{
  "suite": "transcript-pipeline",
  "unit": "ms",
  "revisions": [
    {
      "revision": "v2.1",
      "date": "2026-08-01",
      "operations": {
        "markdown_parse": { "p50": 4.2, "p95": 8.1, "p99": 12.4, "ops_per_sec": 238 },
        "diff_highlight": { "p50": 11.5, "p95": 24.0, "p99": 34.8, "ops_per_sec": 87 },
        "session_replay": { "p50": 28.0, "p95": 54.2, "p99": 71.5, "ops_per_sec": 35 },
        "search_filter":  { "p50": 6.4, "p95": 13.8, "p99": 19.2, "ops_per_sec": 156 },
        "layout_wrap":    { "p50": 9.1, "p95": 17.5, "p99": 23.0, "ops_per_sec": 110 }
      }
    },
    {
      "revision": "v2.2",
      "date": "2026-09-01",
      "operations": {
        "markdown_parse": { "p50": 4.0, "p95": 7.8, "p99": 11.9, "ops_per_sec": 250 },
        "diff_highlight": { "p50": 10.8, "p95": 22.1, "p99": 31.4, "ops_per_sec": 92 },
        "session_replay": { "p50": 26.5, "p95": 51.0, "p99": 68.1, "ops_per_sec": 38 },
        "search_filter":  { "p50": 5.9, "p95": 12.4, "p99": 17.6, "ops_per_sec": 169 },
        "layout_wrap":    { "p50": 8.7, "p95": 16.9, "p99": 22.4, "ops_per_sec": 115 }
      }
    },
    {
      "revision": "v2.3",
      "date": "2026-10-01",
      "operations": {
        "markdown_parse": { "p50": 3.8, "p95": 7.2, "p99": 10.9, "ops_per_sec": 263 },
        "diff_highlight": { "p50": 18.9, "p95": 48.7, "p99": 79.3, "ops_per_sec": 53 },
        "session_replay": { "p50": 24.1, "p95": 46.8, "p99": 62.0, "ops_per_sec": 41 },
        "search_filter":  { "p50": 5.4, "p95": 11.1, "p99": 15.8, "ops_per_sec": 185 },
        "layout_wrap":    { "p50": 13.6, "p95": 31.4, "p99": 46.2, "ops_per_sec": 73 }
      }
    },
    {
      "revision": "v2.4",
      "date": "2026-11-01",
      "operations": {
        "markdown_parse": { "p50": 2.9, "p95": 5.4, "p99": 8.2, "ops_per_sec": 344 },
        "diff_highlight": { "p50": 7.6, "p95": 15.2, "p99": 21.8, "ops_per_sec": 131 },
        "session_replay": { "p50": 19.4, "p95": 36.5, "p99": 49.0, "ops_per_sec": 51 },
        "search_filter":  { "p50": 4.1, "p95": 8.3, "p99": 11.5, "ops_per_sec": 243 },
        "layout_wrap":    { "p50": 6.8, "p95": 13.0, "p99": 17.9, "ops_per_sec": 147 }
      }
    }
  ]
}
"#;

const ARCHITECTURE_NOTES_MD: &str = r#"# Checkout Request Architecture

## Synchronous path
1. **Web / Mobile Client** sends `POST /v1/checkout` with an idempotency key to the **API Gateway**.
2. **API Gateway** calls **Auth Service** to validate the bearer token and checks **Rate Limiter** (backed by **Redis**).
   - Unauthorized requests return `401 Unauthorized`.
   - Throttled requests return `429 Too Many Requests`.
3. Valid requests reach **Checkout Orchestrator**:
   - Reads the idempotency cache in **Redis** to short-circuit duplicate retries.
   - Calls **Inventory Service** (`ReserveItems`) with a 15-minute soft lock. If stock is insufficient, returns `409 Conflict` immediately.
   - Calls **Payment Gateway Adapter** to authorize the charge. If payment declines or times out, calls `ReleaseItems` on **Inventory Service** as a compensating action and returns `402 Payment Required` or `504 Gateway Timeout`.
   - Persists the confirmed order row and outbox record transactionally in **Orders PostgreSQL**.
   - Returns `201 Created` with the order ID to the client.

## Asynchronous event path
4. **Outbox Relay** polls uncommitted outbox rows from **Orders PostgreSQL** and publishes `OrderConfirmed` events to the **Event Bus**.
5. Consumers subscribe independently:
   - **Fulfillment Worker** schedules warehouse packing and updates shipment status.
   - **Notification Worker** sends receipt emails and push notifications.
   - **Analytics Sink** streams revenue metrics to the warehouse store.
   - Failed consumer deliveries retry with exponential backoff and route permanently failing messages to the **Dead-Letter Queue**.
"#;

const DIJKSTRA_GRAPH_JSON: &str = r#"{
  "start": "A",
  "target": "F",
  "nodes": [
    { "id": "A", "label": "A (Start)", "x": 80, "y": 170 },
    { "id": "B", "label": "B", "x": 230, "y": 70 },
    { "id": "C", "label": "C", "x": 230, "y": 270 },
    { "id": "D", "label": "D", "x": 420, "y": 70 },
    { "id": "E", "label": "E", "x": 420, "y": 270 },
    { "id": "F", "label": "F (Target)", "x": 590, "y": 170 }
  ],
  "edges": [
    { "from": "A", "to": "B", "weight": 4 },
    { "from": "A", "to": "C", "weight": 2 },
    { "from": "B", "to": "C", "weight": 1 },
    { "from": "C", "to": "B", "weight": 1 },
    { "from": "B", "to": "D", "weight": 5 },
    { "from": "C", "to": "E", "weight": 8 },
    { "from": "C", "to": "D", "weight": 10 },
    { "from": "D", "to": "E", "weight": 2 },
    { "from": "D", "to": "F", "weight": 6 },
    { "from": "E", "to": "F", "weight": 3 }
  ]
}
"#;

const NOTIFICATION_SETTINGS_SPEC_MD: &str = r#"# Notification Settings Panel Specification

## Sections
1. **Delivery channels**
   - Toggle: Desktop notifications (default: on)
   - Toggle: Mobile push notifications (default: on)
   - Toggle: Sound alerts (default: off)
   - Select: Digest cadence (`Immediate`, `Every 15 minutes`, `Hourly`, `Daily summary`)

2. **Quiet hours**
   - Toggle: Enable quiet hours (default: on)
   - Time range: Start (`22:00`) and End (`07:00`)
   - Toggle: Allow urgent build failures to bypass quiet hours (default: on)

3. **Event categories**
   - Mentions and direct replies (desktop + mobile)
   - Pull request review requests (desktop only)
   - CI check failures on linked pull requests (desktop + mobile)
   - Session completion alerts (desktop only)

4. **Live status summary**
   - Displays a compact live preview card showing whether a sample alert right now would notify immediately, queue for digest, or be silenced by quiet hours based on the selected controls.

## Responsive expectations
- Desktop width (~760 px): two-column layout with controls on the left and sticky live status summary on the right, or structured cards with clear hierarchy.
- Narrow width (~360–390 px): single-column stacked layout with zero horizontal overflow and comfortable touch targets.
"#;

const ORDINARY_FIX_CARGO_TOML: &str = r#"[package]
name = "slugify_fix"
version = "0.1.0"
edition = "2024"
"#;

const ORDINARY_FIX_LIB_RS: &str = r#"//! Small URL slug helper with an intentional bug for evaluation scenarios.

/// Converts arbitrary text into a lowercase ASCII hyphen-separated slug.
///
/// Consecutive non-alphanumeric characters must collapse into a single `-`,
/// and leading or trailing `-` characters must be omitted.
pub fn slugify(input: &str) -> String {
    let mut out = String::new();
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            // Bug: pushes a hyphen for every separator, including leading,
            // trailing, and consecutive separators.
            out.push('-');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::slugify;

    #[test]
    fn simple_words_join_with_hyphens() {
        assert_eq!(slugify("Hello World"), "hello-world");
    }

    #[test]
    fn already_clean_slug_is_preserved() {
        assert_eq!(slugify("release-2026"), "release-2026");
    }

    #[test]
    fn collapses_punctuation_and_trims_edges() {
        assert_eq!(slugify("  Hello,   World!!  "), "hello-world");
    }
}
"#;
