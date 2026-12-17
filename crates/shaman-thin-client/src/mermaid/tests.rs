use shaman_client_model::mermaid::corpus;

use super::*;

#[test]
fn prepares_metadata_matching_client_model_edge_cases() {
    // `title --> B[Next]` is a node ID named `title`, NOT a title directive.
    let diagram = prepare_mermaid_diagram("flowchart TD\n  title --> B[Next]");
    assert_eq!(diagram.kind, "Flowchart");
    assert_eq!(diagram.title, None);
    assert_eq!(diagram.accessible_name, "Flowchart");
    assert_eq!(diagram.fallback_reason, None);

    // Escaped quotes and `<br/>` line breaks in frontmatter titles are cleaned.
    let quoted = prepare_mermaid_diagram(
        "---\ntitle: \"Quoted \\\"Title\\\"<br/>Line 2\"\n---\nflowchart TD\n  A --> B",
    );
    assert_eq!(quoted.title.as_deref(), Some("Quoted \"Title\" Line 2"));
    assert_eq!(quoted.accessible_name, "Flowchart: Quoted \"Title\" Line 2");

    // `-->>` tokenizes as a single 4-byte Operator, not `-->` + `>`.
    let seq = prepare_mermaid_diagram("sequenceDiagram\n  A-->>B: Reply");
    let arrow = seq
        .tokens
        .iter()
        .find(|tok| &seq.source[tok.start as usize..tok.end as usize] == "-->>");
    assert_eq!(arrow.map(|tok| tok.kind), Some(MermaidTokenKind::Operator));
}

#[test]
fn extra_mermaidkit_kinds_have_readable_names() {
    let kanban = prepare_mermaid_diagram("kanban\n  Todo\n    Task one");
    assert_eq!(kanban.kind, "Kanban board");
    assert_eq!(kanban.accessible_name, "Kanban board");
    assert_eq!(kanban.fallback_reason, None);

    let arch = prepare_mermaid_diagram("architecture-beta\n  service api(server)[API]");
    assert_eq!(arch.kind, "Architecture diagram");
}

#[test]
fn empty_and_bare_headers_fall_back_with_distinct_reasons() {
    let words = mermaid_words();
    let empty = prepare_mermaid_diagram("   \n%% only a comment\n");
    assert_eq!(
        empty.fallback_reason.as_deref(),
        Some(words.empty_source.as_str())
    );

    let bare = prepare_mermaid_diagram("graph");
    assert_eq!(
        bare.fallback_reason.as_deref(),
        Some(words.no_drawable_items.as_str())
    );

    let bare_dir = prepare_mermaid_diagram("flowchart TD\n  %% nothing else");
    assert_eq!(
        bare_dir.fallback_reason.as_deref(),
        Some(words.no_drawable_items.as_str())
    );

    let inline_semicolon = prepare_mermaid_diagram("flowchart TD; A --> B");
    assert_eq!(inline_semicolon.fallback_reason, None);
}

#[test]
fn oversized_corpus_generators_fall_back_with_reason() {
    let item_limit = prepare_mermaid_diagram(&corpus::oversized_item_limit_flowchart());
    assert_eq!(
        item_limit.fallback_reason.as_deref(),
        Some("Diagram exceeds limit of 400 items")
    );

    let nesting_limit = prepare_mermaid_diagram(&corpus::oversized_nesting_depth_flowchart());
    assert_eq!(
        nesting_limit.fallback_reason.as_deref(),
        Some("Diagram exceeds maximum nesting depth (8)")
    );

    let byte_limit = prepare_mermaid_diagram(&corpus::oversized_source_bytes_flowchart());
    assert_eq!(
        byte_limit.fallback_reason.as_deref(),
        Some(mermaid_words().too_large.as_str())
    );

    // Wide LR flows with 4 nodes stay drawable (iOS scrolls horizontally).
    for case in corpus::OVERSIZED {
        let diagram = prepare_mermaid_diagram(case.source);
        assert_eq!(
            diagram.fallback_reason, None,
            "wide LR corpus case {} should remain drawable",
            case.id
        );
    }
}

#[test]
fn diamond_nodes_do_not_trigger_nesting_limit() {
    let mut src = String::from("flowchart TD\n");
    for i in 0..15 {
        src.push_str(&format!("  D{i}{{Check {i}?}} --> N{i}[Done]\n"));
    }
    let diagram = prepare_mermaid_diagram(&src);
    assert_eq!(diagram.fallback_reason, None);
}

#[test]
fn er_one_to_many_relations_and_flowchart_box_nodes_do_not_trigger_nesting_limit() {
    let mut er = String::from("erDiagram\n");
    for i in 0..12 {
        er.push_str(&format!("  ENTITY_{i} ||--o{{ ITEM_{i} : owns\n"));
    }
    let er_diagram = prepare_mermaid_diagram(&er);
    assert_eq!(er_diagram.kind, "Entity relationship diagram");
    assert_eq!(er_diagram.fallback_reason, None);

    let mut flowchart = String::from("flowchart TD\n");
    for i in 0..12 {
        flowchart.push_str(&format!("  box --> TARGET_{i}[Item {i} {{raw]\n"));
    }
    let flow_diagram = prepare_mermaid_diagram(&flowchart);
    assert_eq!(flow_diagram.kind, "Flowchart");
    assert_eq!(flow_diagram.fallback_reason, None);
}

#[test]
fn multiline_init_directive_does_not_obscure_header_token() {
    let src = "\
%%{
  init: {
    'theme': 'base'
  }
}%%
flowchart TD
  A[Start] --> B[End]";
    let diagram = prepare_mermaid_diagram(src);
    assert_eq!(diagram.kind, "Flowchart");
    assert_eq!(diagram.header_token.as_deref(), Some("flowchart"));
    assert_eq!(diagram.fallback_reason, None);
}

#[test]
fn prepare_derives_clean_svg_and_png_filenames() {
    let titled =
        prepare_mermaid_diagram("---\ntitle: Request / Auth Flow\n---\nflowchart LR\n  A --> B");
    assert_eq!(titled.svg_filename, "request-auth-flow.svg");
    assert_eq!(titled.png_filename, "request-auth-flow.png");

    let untitled = prepare_mermaid_diagram("sequenceDiagram\n  Alice->>Bob: Hi");
    assert_eq!(untitled.svg_filename, "sequence-diagram.svg");
    assert_eq!(untitled.png_filename, "sequence-diagram.png");

    let reserved = prepare_mermaid_diagram("---\ntitle: CON\n---\nflowchart TD\n  A --> B");
    assert_eq!(reserved.svg_filename, "diagram.svg");
    assert_eq!(reserved.png_filename, "diagram.png");
}

#[test]
fn mermaid_words_include_viewer_copy_and_share_labels() {
    let words = mermaid_words();
    assert_eq!(words.expand, "Expand");
    assert_eq!(words.back_to_message, "Back to message");
    assert_eq!(words.copy_source, "Copy source");
    assert_eq!(words.copy_image, "Copy image");
    assert_eq!(words.copy_markdown, "Copy Markdown");
    assert_eq!(words.share_svg, "Share as SVG");
    assert_eq!(words.share_png, "Share as PNG");
    assert_eq!(words.zoom_in, "Zoom in");
    assert_eq!(words.zoom_out, "Zoom out");
    assert_eq!(words.fit, "Fit");
    assert_eq!(words.reset, "Reset");

    let diagram = prepare_mermaid_diagram("---\ntitle: Request flow\n---\nflowchart LR\n  A --> B");
    assert_eq!(diagram.expand_label, "Expand, Flowchart: Request flow");
    assert_eq!(
        diagram.more_actions_label,
        "Diagram actions, Flowchart: Request flow"
    );
    assert_eq!(diagram.source_heading, "Flowchart: Request flow · source");
    assert_eq!(mermaid_zoom_percent(125), "125%");
    assert_eq!(
        mermaid_viewport_description(125, -24, 12, "Flowchart: Request flow"),
        "125%, offset -24, 12. Flowchart: Request flow"
    );
    assert_eq!(
        mermaid_viewport_description(100, 0, 0, "  "),
        "100%, offset 0, 0"
    );
}
