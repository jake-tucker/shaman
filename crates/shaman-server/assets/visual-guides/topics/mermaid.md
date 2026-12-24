# Portable Mermaid subset

## When to use Mermaid
- Prefer clear prose or Markdown tables for simple lists, small comparisons, or short answers.
- Volunteer a fenced `mermaid` block when it clarifies architecture, control flow, state transitions, message sequences, or component relationships.
- Always honour explicit user preferences (for example plain text, tables only, or a specific diagram format).
- Mermaid renders in Markdown surfaces (agent messages, visible reasoning, plans, and issue descriptions); raw tool output and user prompts stay verbatim.

## Verified portable subset (desktop Rune, TUI mmdflux, and iOS MermaidKit)
These four diagram families and constructs are verified by shared fixtures to render cleanly and preserve common labels across desktop, terminal, and iOS clients:
- **Flowcharts** (`flowchart TD`, `flowchart LR`, `graph TD`): rectangular `[Label]`, rounded `(Label)`, stadium `([Label])`, and diamond `{Label}` nodes; solid (`-->`), dotted (`-.->`), and labelled (`-->|Label|`) edges; `subgraph id [Label] ... end` grouping; optional YAML frontmatter `title:` and `accTitle:`. Prefer `TD` (top-down) over wide `LR` chains so diagrams stay within typical terminal widths.
- **Sequence diagrams** (`sequenceDiagram`): `participant` and `actor` with `as` aliases, solid (`->>`) and dashed (`-->>`) messages, `Note over` / `Note left of` / `Note right of`, and `alt`/`else`/`end` and `loop`/`end` frames.
- **State diagrams** (`stateDiagram-v2`): `[*]` start and end pseudostates, labelled transitions (`A --> B : label`), and composite `state Name { ... }`.
- **Class diagrams** (`classDiagram`): class blocks with members (`+field`, `+method()`), inheritance (`<|--`), and labelled associations (`-->`).

## Client renderer capabilities and limitations
- **Desktop (Rune native streaming renderer)**: Draws progressively as complete lines arrive. Supports the four portable families plus `pie`, `erDiagram`, `gantt`, `gitGraph`, `mindmap`, `timeline`, `journey`, `quadrantChart`, `xychart-beta`, `sankey-beta`, `block-beta`, `requirementDiagram`, and C4 diagrams (`C4Context` through `C4Deployment`). Enforces default complexity caps of 400 items and 8 nesting levels. Leniently skips individual unrecognized statements while at least one valid item draws.
- **Terminal / TUI (mmdflux Unicode renderer)**: Renders the four portable families (`flowchart`/`graph`, `sequenceDiagram`, `stateDiagram-v2`, `classDiagram`) as Unicode box drawing in every terminal (including graphics terminals) once the fence closes. Caps source size at 64 KiB and falls back to source when the rendered width exceeds available terminal columns.
- **iOS (MermaidKit native renderer)**: Renders completed Mermaid fences across the four portable families and extended diagram types natively, with light/dark appearance adaptation, Dynamic Type scaling, horizontal scrolling for wide diagrams, per-diagram source toggling, and shared 400-item / 8-nesting / 50 KB complexity limits. Keep labels short and favour vertical (`TD`) layouts for narrow screens.
- Do not restrict every diagram to the smallest renderer: if a desktop-extended type (such as `erDiagram`, `gantt`, `pie`, or `gitGraph`) genuinely fits the subject better, use it—desktop draws it natively and terminals degrade cleanly to highlighted source.

## Source fallback and accessibility
- When syntax is unsupported, invalid, empty, exceeds complexity or nesting limits, or is too wide for a terminal, Shaman displays syntax-highlighted Mermaid source with a short reason rather than hiding the diagram.
- Readers can toggle any rendered diagram to source and back, including when a renderer accepted only part of a diagram.
- Give non-trivial diagrams a concise title (YAML frontmatter `title:` or `accTitle:` for portable diagrams, or diagram `title` on diagram types that support it such as `gantt` and `pie`) and concise node labels so screen readers and narrow viewports can follow them.
- Treat styling directives (`classDef`, `class`, `style`) as optional accents: desktop applies tints while the terminal renderer keeps the core structure readable.
