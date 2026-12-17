//! Shared Mermaid verification corpus exercised across Shaman's client renderers
//! (desktop Rune Mermaid, TUI `mmdflux` Unicode, and future iOS MermaidKit #1214).
//!
//! Each entry carries a representative Mermaid source, its expected diagram kind
//! and accessible title metadata, the semantic labels every drawing renderer
//! must preserve (without demanding identical layout), and its corpus category.
//!
//! ## Verified portable subset (desktop Rune + TUI `mmdflux`; iOS pending #1214)
//!
//! Every diagram family and construct below is verified 1-for-1 by fixtures in
//! [`PORTABLE_VALID`] (and optional styling directives in [`PARTIAL`]) across
//! both desktop Rune and TUI `mmdflux`:
//! - **Flowcharts** (`flowchart TD`, `flowchart LR`, `graph TD`): rectangular
//!   `[Label]`, rounded `(Label)`, stadium `([Label])`, and diamond `{Label}`
//!   nodes; solid (`-->`), dotted (`-.->`), and labelled (`-->|Label|`) edges;
//!   `subgraph id [Label] ... end` grouping; optional YAML frontmatter `title:`
//!   and `accTitle:`. Prefer `TD` (top-down) over wide `LR` chains so diagrams
//!   stay within typical terminal widths.
//! - **Sequence diagrams** (`sequenceDiagram`): `participant` and `actor` with
//!   `as` aliases, solid (`->>`) and dashed (`-->>`) messages, `Note over` /
//!   `Note left of` / `Note right of`, and `alt`/`else`/`end` and `loop`/`end`
//!   frames.
//! - **State diagrams** (`stateDiagram-v2`): `[*]` start and end pseudostates,
//!   labelled transitions (`A --> B : label`), and composite `state Name { ... }`.
//! - **Class diagrams** (`classDiagram`): class blocks with members
//!   (`+field`, `+method()`), inheritance (`<|--`), and labelled associations
//!   (`-->`).
//! - **Optional styling directives**: `classDef`, `class`, and `style` (desktop
//!   applies tints while TUI renders the underlying structure cleanly).
//!
//! Desktop (`rune-mermaid`) also renders additional diagram types natively
//! (`pie`, `erDiagram`, `gantt`, `gitGraph`, `mindmap`, `timeline`, `journey`,
//! `quadrantChart`, `xychart-beta`, `sankey-beta`, `block-beta`,
//! `requirementDiagram`, and C4 diagrams); the TUI (`mmdflux`) falls back to
//! syntax-highlighted source with a short reason for those types.

/// Corpus classification used to assert expected behaviour across clients.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CorpusCategory {
    /// Verified to render cleanly across all implemented clients (desktop + TUI;
    /// iOS verification pending #1214), preserving meaning and semantic labels.
    PortableValid,
    /// Valid Mermaid rendered natively on desktop (`rune-mermaid`) while the TUI
    /// (`mmdflux`) falls back cleanly to syntax-highlighted source with a reason.
    DesktopExtended,
    /// Diagrams mixing valid syntax with styling directives, unrecognized lines,
    /// or unclosed streaming prefixes to verify partial handling and source access.
    Partial,
    /// Unsupported diagram types, empty blocks, or headers with no valid items;
    /// every client must fall back cleanly to syntax-highlighted source.
    Unsupported,
    /// Diagrams that exceed narrow terminal width or renderer complexity caps.
    Oversized,
}

/// One shared Mermaid corpus fixture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CorpusCase {
    pub id: &'static str,
    pub category: CorpusCategory,
    pub expected_kind: &'static str,
    pub expected_title: Option<&'static str>,
    pub source: &'static str,
    /// Semantic labels (node labels, participant names, edge labels, state names,
    /// class/member names) that must remain legible in any renderer that draws
    /// the diagram, independent of layout coordinates.
    pub semantic_labels: &'static [&'static str],
    pub notes: &'static str,
}

/// Diagrams in the verified portable subset (desktop + TUI; iOS pending #1214).
pub const PORTABLE_VALID: &[CorpusCase] = &[
    CorpusCase {
        id: "flowchart_td_branching",
        category: CorpusCategory::PortableValid,
        expected_kind: "Flowchart",
        expected_title: None,
        source: concat!(
            "flowchart TD\n",
            "  Start([Receive prompt]) --> Check{Valid input?}\n",
            "  Check -->|Yes| Run[Run turn]\n",
            "  Check -.->|No| Reject(Return error)\n",
            "  Run --> Done([Complete])",
        ),
        semantic_labels: &[
            "Receive prompt",
            "Valid input?",
            "Yes",
            "Run turn",
            "No",
            "Return error",
            "Complete",
        ],
        notes: "Top-down flowchart with stadium/diamond/rect/rounded nodes and labelled solid/dotted edges.",
    },
    CorpusCase {
        id: "graph_td_acc_title",
        category: CorpusCategory::PortableValid,
        expected_kind: "Flowchart",
        expected_title: Some("Build pipeline"),
        source: concat!(
            "graph TD\n",
            "  accTitle: Build pipeline\n",
            "  A(Fetch sources) --> B[Compile]\n",
            "  B --> C[Run tests]",
        ),
        semantic_labels: &["Fetch sources", "Compile", "Run tests"],
        notes: "Legacy `graph TD` header with rounded node and `accTitle:` accessible title.",
    },
    CorpusCase {
        id: "flowchart_td_subgraph",
        category: CorpusCategory::PortableValid,
        expected_kind: "Flowchart",
        expected_title: None,
        source: concat!(
            "flowchart TD\n",
            "  Client[Client UI] --> Broker[Broker]\n",
            "  subgraph Server [Server core]\n",
            "    Broker --> Store[Session store]\n",
            "  end",
        ),
        semantic_labels: &["Client UI", "Broker", "Server core", "Session store"],
        notes: "Flowchart with a labelled subgraph boundary and cross-boundary edge.",
    },
    CorpusCase {
        id: "flowchart_lr_compact",
        category: CorpusCategory::PortableValid,
        expected_kind: "Flowchart",
        expected_title: None,
        source: "flowchart LR\n  A[Input] --> B[Parse] --> C[Emit]",
        semantic_labels: &["Input", "Parse", "Emit"],
        notes: "Compact left-to-right chain short enough to fit standard 80-column terminals.",
    },
    CorpusCase {
        id: "flowchart_frontmatter_title",
        category: CorpusCategory::PortableValid,
        expected_kind: "Flowchart",
        expected_title: Some("Request lifecycle"),
        source: concat!(
            "---\n",
            "title: Request lifecycle\n",
            "---\n",
            "flowchart TD\n",
            "  A[Admit] --> B[Stream]\n",
            "  B --> C[Settle]",
        ),
        semantic_labels: &["Admit", "Stream", "Settle"],
        notes: "YAML frontmatter title supplies accessible naming across clients.",
    },
    CorpusCase {
        id: "sequence_conversation",
        category: CorpusCategory::PortableValid,
        expected_kind: "Sequence diagram",
        expected_title: None,
        source: concat!(
            "sequenceDiagram\n",
            "  actor U as User\n",
            "  participant S as Server\n",
            "  U->>S: Submit prompt\n",
            "  Note over S: Stream turn\n",
            "  alt Success\n",
            "    S-->>U: Final answer\n",
            "  else Failure\n",
            "    S-->>U: Error notice\n",
            "  end",
        ),
        semantic_labels: &[
            "User",
            "Server",
            "Submit prompt",
            "Stream turn",
            "Success",
            "Final answer",
            "Failure",
            "Error notice",
        ],
        notes: "Sequence diagram with actor/participant aliases, Note over, solid/dashed arrows, and alt/else frame.",
    },
    CorpusCase {
        id: "sequence_loop_and_side_notes",
        category: CorpusCategory::PortableValid,
        expected_kind: "Sequence diagram",
        expected_title: None,
        source: concat!(
            "sequenceDiagram\n",
            "  participant A as Agent\n",
            "  participant B as Broker\n",
            "  Note left of A: Poll loop\n",
            "  loop Until settled\n",
            "    A->>B: Read status\n",
            "    B-->>A: Snapshot\n",
            "  end\n",
            "  Note right of B: Settled",
        ),
        semantic_labels: &[
            "Agent",
            "Broker",
            "Poll loop",
            "Until settled",
            "Read status",
            "Snapshot",
            "Settled",
        ],
        notes: "Sequence diagram with Note left of, Note right of, and loop block.",
    },
    CorpusCase {
        id: "state_v2_lifecycle",
        category: CorpusCategory::PortableValid,
        expected_kind: "State diagram",
        expected_title: None,
        source: concat!(
            "stateDiagram-v2\n",
            "  [*] --> Idle\n",
            "  Idle --> Working : prompt\n",
            "  state Working {\n",
            "    [*] --> Streaming\n",
            "    Streaming --> Settling\n",
            "  }\n",
            "  Working --> Idle : settled\n",
            "  Idle --> [*]",
        ),
        semantic_labels: &[
            "Idle",
            "Working",
            "prompt",
            "Streaming",
            "Settling",
            "settled",
        ],
        notes: "State diagram v2 with start and end [*] pseudostates, labelled transitions, and composite state.",
    },
    CorpusCase {
        id: "class_relationships",
        category: CorpusCategory::PortableValid,
        expected_kind: "Class diagram",
        expected_title: None,
        source: concat!(
            "classDiagram\n",
            "  class Provider {\n",
            "    +String name\n",
            "    +start()\n",
            "  }\n",
            "  class CodexProvider {\n",
            "    +resume()\n",
            "  }\n",
            "  Provider <|-- CodexProvider\n",
            "  Broker --> Provider : hosts",
        ),
        semantic_labels: &[
            "Provider",
            "name",
            "start",
            "CodexProvider",
            "resume",
            "Broker",
            "hosts",
        ],
        notes: "Class diagram with member blocks, inheritance, and labelled association.",
    },
];

/// Valid Mermaid diagram families rendered natively on desktop (`rune-mermaid`)
/// while TUI (`mmdflux`) falls back to syntax-highlighted source.
pub const DESKTOP_EXTENDED: &[CorpusCase] = &[
    CorpusCase {
        id: "desktop_pie_chart",
        category: CorpusCategory::DesktopExtended,
        expected_kind: "Pie chart",
        expected_title: Some("Token share"),
        source: concat!(
            "pie title Token share\n",
            "  \"Input\" : 60\n",
            "  \"Output\" : 40",
        ),
        semantic_labels: &["Token share", "Input", "Output"],
        notes: "Supported by desktop Rune (with inline `title`); TUI falls back with unsupported diagram type.",
    },
    CorpusCase {
        id: "desktop_er_diagram",
        category: CorpusCategory::DesktopExtended,
        expected_kind: "Entity relationship diagram",
        expected_title: None,
        source: concat!(
            "erDiagram\n",
            "  SESSION ||--o{ TURN : contains\n",
            "  TURN ||--o{ MESSAGE : emits",
        ),
        semantic_labels: &["SESSION", "TURN", "MESSAGE", "contains", "emits"],
        notes: "Supported by desktop Rune; TUI falls back with unsupported diagram type.",
    },
    CorpusCase {
        id: "desktop_gantt_chart",
        category: CorpusCategory::DesktopExtended,
        expected_kind: "Gantt chart",
        expected_title: Some("Release plan"),
        source: concat!(
            "gantt\n",
            "  title Release plan\n",
            "  dateFormat YYYY-MM-DD\n",
            "  section Build\n",
            "  Implement :a1, 2026-01-01, 3d\n",
            "  Verify :after a1, 2d",
        ),
        semantic_labels: &["Release plan", "Build", "Implement", "Verify"],
        notes: "Supported by desktop Rune (with body `title`); TUI falls back with unsupported diagram type.",
    },
    CorpusCase {
        id: "desktop_git_graph",
        category: CorpusCategory::DesktopExtended,
        expected_kind: "Git graph",
        expected_title: None,
        source: concat!(
            "gitGraph\n",
            "  commit id: \"init\"\n",
            "  branch feature\n",
            "  checkout feature\n",
            "  commit id: \"feat\"\n",
            "  checkout main\n",
            "  merge feature",
        ),
        semantic_labels: &["main", "feature", "init", "feat"],
        notes: "Supported by desktop Rune; TUI falls back with unsupported diagram type.",
    },
];

/// Partial/lenient and streaming-prefix diagrams verifying graceful handling and
/// continued access to source.
pub const PARTIAL: &[CorpusCase] = &[
    CorpusCase {
        id: "partial_styled_flowchart",
        category: CorpusCategory::Partial,
        expected_kind: "Flowchart",
        expected_title: None,
        source: concat!(
            "flowchart TD\n",
            "  classDef accent fill:#336699,color:#ffffff\n",
            "  A[Draft] --> B[Published]\n",
            "  class B accent\n",
            "  style A fill:#224466,color:#ffffff",
        ),
        semantic_labels: &["Draft", "Published"],
        notes: "Styling directives (`classDef`/`class`/`style`) tint desktop nodes while TUI still renders core nodes cleanly.",
    },
    CorpusCase {
        id: "partial_unrecognized_statement",
        category: CorpusCategory::Partial,
        expected_kind: "Flowchart",
        expected_title: None,
        source: concat!(
            "flowchart TD\n",
            "  A[Alpha] --> B[Bravo]\n",
            "  %% unsupported directive line below\n",
            "  unknownKeyword foo bar baz",
        ),
        semantic_labels: &["Alpha", "Bravo"],
        notes: "Desktop leniently skips unrecognized statements while keeping Show source available; TUI mmdflux also skips unrecognized statements while keeping Show source available.",
    },
    CorpusCase {
        id: "partial_unclosed_stream_prefix",
        category: CorpusCategory::Partial,
        expected_kind: "Flowchart",
        expected_title: None,
        source: "flowchart TD\n  A[Collect] --> B[Render]\n  B --> C[Incompl",
        semantic_labels: &["Collect", "Render"],
        notes: "Unclosed streaming prefix: desktop draws complete lines progressively while TUI waits for the closing fence before rendering Unicode.",
    },
];

/// Diagrams unsupported across both desktop and TUI, requiring readable source
/// fallback with a short reason.
pub const UNSUPPORTED: &[CorpusCase] = &[
    CorpusCase {
        id: "unsupported_kanban",
        category: CorpusCategory::Unsupported,
        expected_kind: "Mermaid diagram",
        expected_title: None,
        source: "kanban\n  Todo\n    Task one",
        semantic_labels: &[],
        notes: "Unsupported diagram header across desktop and TUI.",
    },
    CorpusCase {
        id: "unsupported_empty",
        category: CorpusCategory::Unsupported,
        expected_kind: "Mermaid diagram",
        expected_title: None,
        source: "   \n%% only a comment\n",
        semantic_labels: &[],
        notes: "Empty/comment-only source falls back with empty-source reason.",
    },
    CorpusCase {
        id: "unsupported_no_valid_items",
        category: CorpusCategory::Unsupported,
        expected_kind: "Flowchart",
        expected_title: None,
        source: "flowchart TD\n  --> <-- :::",
        semantic_labels: &[],
        notes: "Recognized header with no valid items falls back to readable source.",
    },
];

/// Diagrams that exceed narrow terminal widths (or even the default 80-column
/// TUI transcript column) while remaining valid on desktop.
pub const OVERSIZED: &[CorpusCase] = &[
    CorpusCase {
        id: "oversized_wide_lr_flow",
        category: CorpusCategory::Oversized,
        expected_kind: "Flowchart",
        expected_title: None,
        source: concat!(
            "flowchart LR\n",
            "  A[Ingress] --> B[Auth] --> C[Store] --> D[Renderer]",
        ),
        semantic_labels: &["Ingress", "Auth", "Store", "Renderer"],
        notes: "Too wide for narrow terminals (falls back with width reason), renders on desktop and default 80-column wide TUI.",
    },
    CorpusCase {
        id: "oversized_exceeds_tui_column",
        category: CorpusCategory::Oversized,
        expected_kind: "Flowchart",
        expected_title: None,
        source: concat!(
            "flowchart LR\n",
            "  A[Ingress Gateway] --> B[Auth Service] --> C[Session Store] --> D[Transcript Renderer]",
        ),
        semantic_labels: &[
            "Ingress Gateway",
            "Auth Service",
            "Session Store",
            "Transcript Renderer",
        ],
        notes: "Exceeds even the TUI's default 80-column transcript column (96 cols, falls back with width reason), while rendering natively on desktop.",
    },
];

/// Generates a valid flowchart with 410 chained nodes, exceeding desktop
/// `rune-mermaid`'s default 400-item complexity limit.
pub fn oversized_item_limit_flowchart() -> String {
    use std::fmt::Write as _;
    let mut source = String::from("flowchart TD\n");
    for i in 0..410 {
        let _ = writeln!(source, "  N{i}[Step {i}] --> N{}[Step {}]", i + 1, i + 1);
    }
    source
}

/// Generates a flowchart with 10 nested subgraphs, exceeding desktop
/// `rune-mermaid`'s 8-level nesting depth limit.
pub fn oversized_nesting_depth_flowchart() -> String {
    use std::fmt::Write as _;
    let mut source = String::from("flowchart TD\n");
    for depth in 0..10 {
        let indent = "  ".repeat(depth + 1);
        let _ = writeln!(source, "{indent}subgraph S{depth}[Layer {depth}]");
    }
    let inner_indent = "  ".repeat(11);
    let _ = writeln!(source, "{inner_indent}A[Deep] --> B[Node]");
    for depth in (0..10).rev() {
        let indent = "  ".repeat(depth + 1);
        let _ = writeln!(source, "{indent}end");
    }
    source
}

/// Generates a flowchart exceeding TUI `mmdflux`'s 64 KiB source byte cap (and
/// desktop `rune-mermaid`'s 400-item limit).
pub fn oversized_source_bytes_flowchart() -> String {
    use std::fmt::Write as _;
    let mut source = String::from("flowchart TD\n");
    let mut i = 0usize;
    while source.len() <= 66 * 1024 {
        let _ = writeln!(
            source,
            "  N{i}[Long label number {i:04} for byte limit check] --> N{}",
            i + 1
        );
        i += 1;
    }
    source
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mermaid::metadata;

    #[test]
    fn shared_corpus_metadata_matches_every_entry() {
        for group in [
            PORTABLE_VALID,
            DESKTOP_EXTENDED,
            PARTIAL,
            UNSUPPORTED,
            OVERSIZED,
        ] {
            for case in group {
                let meta = metadata(case.source);
                assert_eq!(
                    meta.kind, case.expected_kind,
                    "corpus case {} kind mismatch",
                    case.id
                );
                assert_eq!(
                    meta.title.as_deref(),
                    case.expected_title,
                    "corpus case {} title mismatch",
                    case.id
                );
            }
        }
    }
}
