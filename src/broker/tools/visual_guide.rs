//! `read_visual_guide`: the provider-neutral Broker Tool through which any
//! Agent retrieves Shaman's concise visual authoring index and topic guides
//! without coupling discovery to provider-owned skills (issues #1217, #1236).
//!
//! Topics are declared in a single static registry ([`TOPICS`]) with an
//! explicit capability gate (`requires_html_authoring`) so interactive HTML
//! visual authoring topics (#1236) plug directly into the same index, lookup,
//! and availability filtering without changing the tool contract.

use serde::Serialize;
use serde_json::{Value, json};

use super::{BrokerTool, BrokerTools, ToolCall, ToolRefusal, takes_only};
use crate::broker::BrokerProfile;

pub(super) const DESCRIPTION: &str = "\
Read concise Shaman visual authoring guidance by topic. Call with no `topic` (or \
`topic: \"index\"`) to list available topics, or pass a topic ID such as \"mermaid\" for the \
verified portable Mermaid subset, client renderer limitations, and source fallback behaviour. \
Prefer clear prose or tables for simple answers, volunteer Mermaid when it clarifies \
relationships or flows, and honour explicit user preferences. Available in every session mode \
(ordinary, read-only, planning, Sidekick, subagent, and remote), including when HTML visual \
authoring (`visuals.previewBrowser`) is disabled.";

pub(super) fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "topic": {
                "type": "string",
                "description": "Topic ID to read (for example \"mermaid\"). Omit or pass \"index\" for the concise topic index.",
            },
        },
        "additionalProperties": false,
    })
}

/// One built-in visual guide topic served by `read_visual_guide`.
#[derive(Clone, Copy, Debug)]
struct GuideTopic {
    id: &'static str,
    title: &'static str,
    summary: &'static str,
    /// When true, the topic is only advertised and returned while interactive
    /// HTML visual authoring is enabled (`visuals.previewBrowser != disabled`).
    requires_html_authoring: bool,
    aliases: &'static [&'static str],
    content: &'static str,
}

impl GuideTopic {
    const fn is_available(self, html_authoring_enabled: bool) -> bool {
        !self.requires_html_authoring || html_authoring_enabled
    }

    fn matches(self, query: &str) -> bool {
        self.id.eq_ignore_ascii_case(query)
            || self
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(query))
    }
}

const INDEX_SUMMARY: &str = "\
Prefer clear prose or Markdown tables for simple answers. Volunteer a Mermaid diagram when it \
clarifies relationships, flows, states, or interactions, and honour explicit user requests for \
plain text or a specific format.";

const MERMAID_GUIDE: &str = "\
# Portable Mermaid subset

## When to use Mermaid
- Prefer clear prose or Markdown tables for simple lists, small comparisons, or short answers.
- Volunteer a fenced `mermaid` block when it clarifies architecture, control flow, state transitions, message sequences, or component relationships.
- Always honour explicit user preferences (for example plain text, tables only, or a specific diagram format).
- Mermaid renders in Markdown surfaces (agent messages, visible reasoning, plans, and issue descriptions); raw tool output and user prompts stay verbatim.

## Verified portable subset (desktop Rune and TUI mmdflux; iOS verification pending)
These four diagram families and constructs are verified by shared fixtures to render cleanly and preserve common labels across desktop and terminal clients:
- **Flowcharts** (`flowchart TD`, `flowchart LR`, `graph TD`): rectangular `[Label]`, rounded `(Label)`, stadium `([Label])`, and diamond `{Label}` nodes; solid (`-->`), dotted (`-.->`), and labelled (`-->|Label|`) edges; `subgraph id [Label] ... end` grouping; optional YAML frontmatter `title:` and `accTitle:`. Prefer `TD` (top-down) over wide `LR` chains so diagrams stay within typical terminal widths.
- **Sequence diagrams** (`sequenceDiagram`): `participant` and `actor` with `as` aliases, solid (`->>`) and dashed (`-->>`) messages, `Note over` / `Note left of` / `Note right of`, and `alt`/`else`/`end` and `loop`/`end` frames.
- **State diagrams** (`stateDiagram-v2`): `[*]` start and end pseudostates, labelled transitions (`A --> B : label`), and composite `state Name { ... }`.
- **Class diagrams** (`classDiagram`): class blocks with members (`+field`, `+method()`), inheritance (`<|--`), and labelled associations (`-->`).

## Client renderer capabilities and limitations
- **Desktop (Rune native streaming renderer)**: Draws progressively as complete lines arrive. Supports the four portable families plus `pie`, `erDiagram`, `gantt`, `gitGraph`, `mindmap`, `timeline`, `journey`, `quadrantChart`, `xychart-beta`, `sankey-beta`, `block-beta`, `requirementDiagram`, and C4 diagrams (`C4Context` through `C4Deployment`). Enforces default complexity caps of 400 items and 8 nesting levels. Leniently skips individual unrecognized statements while at least one valid item draws.
- **Terminal / TUI (mmdflux Unicode renderer)**: Renders the four portable families (`flowchart`/`graph`, `sequenceDiagram`, `stateDiagram-v2`, `classDiagram`) as Unicode box drawing in every terminal (including graphics terminals) once the fence closes. Caps source size at 64 KiB and falls back to source when the rendered width exceeds available terminal columns.
- **iOS (MermaidKit, verification pending)**: Native mobile rendering; keep labels short and favour vertical (`TD`) layouts for narrow screens.
- Do not restrict every diagram to the smallest renderer: if a desktop-extended type (such as `erDiagram`, `gantt`, `pie`, or `gitGraph`) genuinely fits the subject better, use it—desktop draws it natively and terminals degrade cleanly to highlighted source.

## Source fallback and accessibility
- When syntax is unsupported, invalid, empty, exceeds complexity or nesting limits, or is too wide for a terminal, Shaman displays syntax-highlighted Mermaid source with a short reason rather than hiding the diagram.
- Readers can toggle any rendered diagram to source and back, including when a renderer accepted only part of a diagram.
- Give non-trivial diagrams a concise title (YAML frontmatter `title:` or `accTitle:` for portable diagrams, or diagram `title` on diagram types that support it such as `gantt` and `pie`) and concise node labels so screen readers and narrow viewports can follow them.
- Treat styling directives (`classDef`, `class`, `style`) as optional accents: desktop applies tints while the terminal renderer keeps the core structure readable.";

/// Ordered registry of built-in visual guide topics.
///
/// Interactive HTML visual authoring topics (#1236: design, interaction,
/// animation, libraries, theme, sizing, isolation, preview, publish) append
/// here with `requires_html_authoring: true`.
const TOPICS: &[GuideTopic] = &[GuideTopic {
    id: "mermaid",
    title: "Portable Mermaid subset",
    summary: "Diagram types and syntax verified across Shaman clients, renderer limitations, and source fallback.",
    requires_html_authoring: false,
    aliases: &["diagrams"],
    content: MERMAID_GUIDE,
}];

#[derive(Serialize)]
struct TopicSummary {
    id: &'static str,
    title: &'static str,
    summary: &'static str,
}

#[derive(Serialize)]
struct GuideIndexAnswer {
    kind: &'static str,
    topic: &'static str,
    summary: &'static str,
    html_authoring_enabled: bool,
    topics: Vec<TopicSummary>,
    guidance: String,
}

#[derive(Serialize)]
struct GuideTopicAnswer {
    kind: &'static str,
    topic: &'static str,
    title: &'static str,
    summary: &'static str,
    content: &'static str,
}

fn available_topics(profile: BrokerProfile) -> impl Iterator<Item = &'static GuideTopic> {
    let html_enabled = profile.html_authoring_enabled();
    TOPICS
        .iter()
        .filter(move |topic| topic.is_available(html_enabled))
}

fn index_answer(profile: BrokerProfile) -> Value {
    let html_authoring_enabled = profile.html_authoring_enabled();
    let topics: Vec<TopicSummary> = available_topics(profile)
        .map(|topic| TopicSummary {
            id: topic.id,
            title: topic.title,
            summary: topic.summary,
        })
        .collect();
    let mut guidance = format!("# Shaman visual guide\n\n{INDEX_SUMMARY}\n\n## Available topics\n");
    for topic in &topics {
        guidance.push_str(&format!(
            "- `{}` — {}: {}\n",
            topic.id, topic.title, topic.summary
        ));
    }
    guidance
        .push_str("\nCall `read_visual_guide` with a `topic` ID above to read focused guidance.");
    serde_json::to_value(GuideIndexAnswer {
        kind: "index",
        topic: "index",
        summary: INDEX_SUMMARY,
        html_authoring_enabled,
        topics,
        guidance,
    })
    .expect("visual guide index always serializes")
}

fn topic_answer(topic: &GuideTopic) -> Value {
    serde_json::to_value(GuideTopicAnswer {
        kind: "topic",
        topic: topic.id,
        title: topic.title,
        summary: topic.summary,
        content: topic.content,
    })
    .expect("visual guide topic always serializes")
}

impl BrokerTools {
    /// Answers `read_visual_guide`: returns the concise topic index when
    /// `topic` is omitted or `"index"`, returns the matching topic guide when
    /// available for the caller's profile, or refuses unknown/unavailable
    /// topics with actionable guidance naming the available topic IDs.
    pub(super) fn read_visual_guide(&self, call: &ToolCall) -> Result<Value, ToolRefusal> {
        let tool = BrokerTool::ReadVisualGuide;
        takes_only(tool, &call.arguments, &["topic"])?;

        let requested = match call.arguments.get("topic") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("index") {
                    None
                } else {
                    Some(trimmed)
                }
            }
            Some(_) => {
                return Err(ToolRefusal::new(
                    "read_visual_guide's `topic` must be a string (or omitted for the topic index).",
                ));
            }
        };

        let Some(query) = requested else {
            return Ok(index_answer(call.profile));
        };

        let html_enabled = call.profile.html_authoring_enabled();
        if let Some(topic) = TOPICS.iter().find(|topic| topic.matches(query)) {
            if topic.is_available(html_enabled) {
                return Ok(topic_answer(topic));
            }
            let available = available_topic_list(call.profile);
            return Err(ToolRefusal::new(format!(
                "Visual guide topic `{}` is unavailable because HTML visual authoring is disabled \
                 on this server (`visuals.previewBrowser` is `disabled`). Available topics: \
                 {available}. Call `read_visual_guide` with no `topic` (or `topic: \"index\"`) for \
                 the topic index.",
                topic.id
            )));
        }

        let available = available_topic_list(call.profile);
        Err(ToolRefusal::new(format!(
            "Unknown visual guide topic `{query}`. Available topics: {available}. Call \
             `read_visual_guide` with no `topic` (or `topic: \"index\"`) for the topic index."
        )))
    }
}

fn available_topic_list(profile: BrokerProfile) -> String {
    available_topics(profile)
        .map(|topic| topic.id)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::PreviewBrowserMode;

    #[test]
    fn index_lists_mermaid_and_reflects_html_authoring_state() {
        let enabled = index_answer(BrokerProfile::CONFINED);
        assert_eq!(enabled["kind"], json!("index"));
        assert_eq!(enabled["topic"], json!("index"));
        assert_eq!(enabled["html_authoring_enabled"], json!(true));
        let topics = enabled["topics"].as_array().expect("topics array");
        assert!(topics.iter().any(|t| t["id"] == json!("mermaid")));

        let disabled = index_answer(
            BrokerProfile::CONFINED.with_preview_browser(PreviewBrowserMode::Disabled),
        );
        assert_eq!(disabled["html_authoring_enabled"], json!(false));
        let disabled_topics = disabled["topics"].as_array().expect("topics array");
        assert!(disabled_topics.iter().any(|t| t["id"] == json!("mermaid")));
    }

    #[test]
    fn mermaid_topic_covers_portable_subset_limits_and_fallback_without_worked_examples() {
        let topic = TOPICS
            .iter()
            .find(|topic| topic.id == "mermaid")
            .expect("mermaid topic registered");
        assert!(!topic.requires_html_authoring);
        assert!(topic.matches("mermaid"));
        assert!(topic.matches("MERMAID"));
        assert!(topic.matches("diagrams"));
        for required in [
            "prose or Markdown tables",
            "honour explicit user preferences",
            "flowchart TD",
            "sequenceDiagram",
            "stateDiagram-v2",
            "classDiagram",
            "400 items",
            "8 nesting levels",
            "64 KiB",
            "mmdflux",
            "Rune",
            "MermaidKit",
            "source",
        ] {
            assert!(
                topic.content.contains(required),
                "mermaid guide must cover {required:?}"
            );
        }
        assert!(
            !topic.content.contains("```mermaid"),
            "built-in guide omits worked example fences per #1211"
        );
    }
}
