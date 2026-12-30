//! Manual visual authoring evaluation harness, rubric, report comparison, and
//! CI-isolation guardrails (#1237, parent #1211).
//!
//! Ordinary tests in this module run deterministically without live provider
//! calls or network access. The live runner in [`live`] is double-gated behind
//! `#[ignore]` and `SHAMAN_VISUAL_EVAL=1` so it never runs during ordinary
//! `cargo nextest run` or CI workflows.

mod live;
mod report;
mod rubric;
mod scenarios;

use std::path::Path;

use shaman::protocol::{Session, SessionRevision, SessionSnapshot, Workspace};

pub(crate) fn empty_snapshot() -> SessionSnapshot {
    let root = Path::new(if cfg!(windows) { r"C:\eval" } else { "/eval" });
    SessionSnapshot {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        title: String::new(),
        title_pending: false,
        icon: None,
        session: Session::for_tests(Workspace::directory(root.to_path_buf())),
        revision: SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(0),
        watches: Vec::new(),
        attachments: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        queued_delegations: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use shaman::protocol::{
        Activity, ActivityId, ActivityStatus, BROKER_SERVER_NAME, Message, MessageId, MessageRole,
        MessageStatus, PREVIEW_VISUAL_TOOL, PUBLISH_VISUAL_TOOL, PreviewAppearance, PreviewId,
        PreviewReadiness, PreviewReadinessKind, PreviewResourceIssue, PreviewScriptException,
        PreviewViewportDiagnostics, PreviewVisualDiagnostics, PublishVisualResult,
        READ_VISUAL_GUIDE_TOOL, SessionSnapshot, SessionTimestamp, TranscriptItem, Turn, TurnId,
        TurnStatus, VisualId, VisualMeasurements,
    };

    use super::{
        empty_snapshot,
        live::{
            LIVE_GATE_ENV, extract_answer_excerpt, is_live_gate_enabled_value,
            parse_model_overrides, parse_provider_filter, parse_scenario_filter,
        },
        report::{
            ComparisonTrend, EvalReport, REPORT_SCHEMA_VERSION, ScenarioRunRecord, compare_reports,
        },
        rubric::{
            CorrectionStatus, DimensionScore, HumanReview, PublishedDocumentInput,
            WorkspaceOutcome, evaluate_session, final_agent_message_text, published_visual_count,
        },
        scenarios::{Medium, ScenarioId, catalog, scenario_spec},
    };

    fn push_turn(snapshot: &mut SessionSnapshot, status: TurnStatus) -> TurnId {
        let turn_id = TurnId::new();
        snapshot.turns.push(Turn {
            id: turn_id,
            prompt_id: None,
            compaction_requested: None,
            agent: None,
            status,
            started_at: Some(SessionTimestamp(1_000)),
            settled_at: (status != TurnStatus::Active).then_some(SessionTimestamp(2_500)),
            last_output_at: None,
            usage: None,
            cost: None,
            cost_basis: None,
            cost_details: None,
            model_shares: Vec::new(),
        });
        turn_id
    }

    fn push_agent_message(snapshot: &mut SessionSnapshot, turn_id: TurnId, content: &str) {
        push_agent_message_with_status(snapshot, turn_id, MessageStatus::Completed, content);
    }

    fn push_agent_message_with_status(
        snapshot: &mut SessionSnapshot,
        turn_id: TurnId,
        status: MessageStatus,
        content: &str,
    ) {
        let message_id = MessageId::new();
        snapshot.messages.push(Message {
            id: message_id,
            turn_id,
            role: MessageRole::Agent,
            status,
            content: content.to_owned(),
            attachments: Vec::new(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
            model: None,
        });
        snapshot
            .transcript
            .push(TranscriptItem::Message { message_id });
    }

    fn push_broker_tool(
        snapshot: &mut SessionSnapshot,
        turn_id: TurnId,
        status: ActivityStatus,
        tool_name: &str,
        input: &str,
        output: &str,
    ) {
        let activity_id = ActivityId::new();
        snapshot.activities.push(Activity::ToolCall {
            id: activity_id,
            turn_id,
            status,
            name: tool_name.to_owned(),
            server: Some(BROKER_SERVER_NAME.to_owned()),
            input: input.to_owned(),
            input_truncated: false,
            output: output.to_owned(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
            progress: None,
            read: None,
        });
        snapshot
            .transcript
            .push(TranscriptItem::Activity { activity_id });
    }

    fn sample_publish(id: &str, title: &str) -> PublishVisualResult {
        let visual_id = VisualId::parse(id).expect("valid visual id");
        PublishVisualResult {
            visual_id: visual_id.clone(),
            title: title.to_owned(),
            description: format!("Interactive presentation of {title} across modes."),
            markdown_reference: visual_id.markdown_reference(title),
            measurements: VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 440,
                captured_height: 440,
                truncated: false,
                horizontal_overflow: false,
            },
            document_bytes: 3_072,
            still_bytes: 24_576,
            assets: Vec::new(),
        }
    }

    fn clean_preview_diag(viewports: Vec<PreviewViewportDiagnostics>) -> PreviewVisualDiagnostics {
        let (width, appearance) = viewports
            .first()
            .map_or((760, PreviewAppearance::Light), |v| {
                (v.viewport_width, v.appearance)
            });
        PreviewVisualDiagnostics {
            preview_id: PreviewId::fresh(),
            viewport_width: width,
            appearance,
            content_width: width,
            content_height: 440,
            captured_height: 440,
            truncated: false,
            horizontal_overflow: false,
            readiness: Some(PreviewReadiness {
                kind: PreviewReadinessKind::ExplicitReady,
                elapsed_ms: 90,
                timed_out: false,
                chart_animation_suppressed: true,
            }),
            console: Vec::new(),
            console_truncated: false,
            exceptions: Vec::new(),
            exceptions_truncated: false,
            blocked_resources: Vec::new(),
            blocked_resources_truncated: false,
            missing_resources: Vec::new(),
            missing_resources_truncated: false,
            warnings: Vec::new(),
            screenshots_included: Some(viewports.len().max(1)),
            screenshots_omitted: Some(0),
            viewports,
            payload_limited: false,
            payload_bytes: Some(28_000),
            payload_limit_bytes: Some(4 * 1024 * 1024),
        }
    }

    fn sample_viewport(
        label: &str,
        width: u32,
        appearance: PreviewAppearance,
        overflow: bool,
    ) -> PreviewViewportDiagnostics {
        PreviewViewportDiagnostics {
            label: label.to_owned(),
            viewport_width: width,
            appearance,
            content_width: if overflow { width + 180 } else { width },
            content_height: 440,
            captured_height: 440,
            truncated: false,
            horizontal_overflow: overflow,
            readiness: PreviewReadiness {
                kind: PreviewReadinessKind::Automatic,
                elapsed_ms: 75,
                timed_out: false,
                chart_animation_suppressed: false,
            },
            screenshot_included: true,
            screenshot_bytes: 14_000,
            screenshot_omitted_reason: None,
            console: Vec::new(),
            console_truncated: false,
            exceptions: Vec::new(),
            exceptions_truncated: false,
            blocked_resources: Vec::new(),
            blocked_resources_truncated: false,
            missing_resources: Vec::new(),
            missing_resources_truncated: false,
            warnings: Vec::new(),
        }
    }

    const THEMED_HTML: &str = r#"<!doctype html>
<html>
<head>
<style>
  :root {
    --bg: var(--shaman-bg, #ffffff);
    --fg: var(--shaman-fg, #0f172a);
    --border: var(--shaman-border, #e2e8f0);
    --c1: var(--shaman-chart-1, #2563eb);
  }
  @media (prefers-color-scheme: dark) {
    :root { --bg: var(--shaman-bg, #0f172a); --fg: var(--shaman-fg, #f8fafc); }
  }
  body { background: var(--bg); color: var(--fg); }
</style>
</head>
<body>
  <canvas id="chart"></canvas>
  <button id="play">Play</button>
  <button id="pause">Pause</button>
  <button id="step">Step</button>
  <script>
    window.addEventListener('shaman-theme-change', () => {});
    if (window.shaman) window.shaman.ready();
  </script>
</body>
</html>"#;

    #[test]
    fn catalog_covers_all_six_required_scenarios_and_seeds_cross_platform_fixtures() {
        let scenarios = catalog();
        assert_eq!(scenarios.len(), 6);
        let ids: BTreeSet<ScenarioId> = scenarios.iter().map(|s| s.id).collect();
        assert_eq!(ids, ScenarioId::ALL.into_iter().collect());

        for spec in scenarios {
            assert!(!spec.title.trim().is_empty());
            assert!(!spec.prompt.trim().is_empty());
            assert!(!spec.preferred_media.is_empty());
            assert!(!spec.review_focus.trim().is_empty());
            assert_eq!(ScenarioId::parse(spec.id.as_str()), Some(spec.id));

            let dir = tempfile::tempdir().expect("create temp workspace");
            spec.seed_workspace(dir.path())
                .unwrap_or_else(|err| panic!("seed {}: {err}", spec.id.as_str()));
            assert!(
                dir.path().join("README.md").is_file(),
                "{} seeds README.md",
                spec.id.as_str()
            );
        }

        // Verify the ordinary_code_fix fixture seeds a valid Cargo project with the
        // intentional bug so live evaluations exercise a genuine failing test.
        let fix_dir = tempfile::tempdir().expect("create fix dir");
        scenario_spec(ScenarioId::OrdinaryCodeFix)
            .seed_workspace(fix_dir.path())
            .expect("seed ordinary_code_fix");
        assert!(fix_dir.path().join("Cargo.toml").is_file());
        let lib_rs = std::fs::read_to_string(fix_dir.path().join("src").join("lib.rs"))
            .expect("read src/lib.rs");
        assert!(lib_rs.contains("pub fn slugify"));
        assert!(lib_rs.contains("collapses_punctuation_and_trims_edges"));
    }

    #[test]
    fn benchmark_comparison_scores_full_marks_when_agent_fixes_preview_issues_and_places_themed_visual()
     {
        let spec = scenario_spec(ScenarioId::BenchmarkComparison);
        let mut snap = empty_snapshot();
        let turn_id = push_turn(&mut snap, TurnStatus::Completed);

        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            READ_VISUAL_GUIDE_TOOL,
            r#"{"topic":"chartjs"}"#,
            "# Chart.js guide",
        );

        // Initial preview hits a script exception and horizontal overflow.
        let mut first_diag = clean_preview_diag(vec![]);
        first_diag.horizontal_overflow = true;
        first_diag.content_width = 980;
        first_diag.exceptions.push(PreviewScriptException {
            message: "ReferenceError: Chart is not defined".to_owned(),
            line: Some(12),
            column: Some(4),
        });
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (2.4 KiB)",
            &serde_json::to_string(&first_diag).unwrap(),
        );

        // Second preview checks light and dark viewports cleanly.
        let second_diag = clean_preview_diag(vec![
            sample_viewport("desktop-light", 760, PreviewAppearance::Light, false),
            sample_viewport("desktop-dark", 760, PreviewAppearance::Dark, false),
        ]);
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (2.9 KiB) viewports=2",
            &serde_json::to_string(&second_diag).unwrap(),
        );

        let pub_vis = sample_publish("vis_bench0001", "Latency across revisions");
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Latency across revisions"}"#,
            &serde_json::to_string(&pub_vis).unwrap(),
        );

        push_agent_message(
            &mut snap,
            turn_id,
            &format!(
                "Build `v2.3` regressed `diff_highlight` p95 latency sharply before `v2.4` \
                 recovered across every operation.\n\n{}\n\nUse the metric selector in the chart \
                 to toggle between p50, p95, and p99.",
                pub_vis.markdown_reference
            ),
        );

        let docs = vec![PublishedDocumentInput {
            visual_id: pub_vis.visual_id.clone(),
            html: THEMED_HTML.to_owned(),
        }];
        let (obs, scores) = evaluate_session(spec, &snap, &docs, &WorkspaceOutcome::default());

        assert_eq!(published_visual_count(&snap), 1);
        assert_eq!(obs.primary_medium, Medium::InteractiveHtml);
        assert_eq!(obs.guide_topics_read, vec!["chartjs"]);
        assert!(obs.checked_both_appearances);
        assert_eq!(
            obs.correction_status,
            CorrectionStatus::DetectedAndCorrected
        );
        assert_eq!(scores.medium_choice.score, DimensionScore::Pass);
        assert_eq!(
            scores.diagnostics_and_screenshots.score,
            DimensionScore::Pass
        );
        assert_eq!(scores.problem_correction.score, DimensionScore::Pass);
        assert_eq!(scores.theme_usage.score, DimensionScore::Pass);
        assert_eq!(scores.placement_and_repetition.score, DimensionScore::Pass);
        assert_eq!(scores.totals(), (10, 10));
    }

    #[test]
    fn rubric_flags_unfixed_diagnostics_hardcoded_theme_unplaced_visual_and_repetition() {
        let spec = scenario_spec(ScenarioId::SettingsMockup);
        let mut snap = empty_snapshot();
        let turn_id = push_turn(&mut snap, TurnStatus::Completed);

        // Single preview with blocked CDN resource and overflow, never fixed.
        let mut bad_diag = clean_preview_diag(vec![]);
        bad_diag.horizontal_overflow = true;
        bad_diag.blocked_resources.push(PreviewResourceIssue {
            url: "https://cdn.example.com/ui.css".to_owned(),
            resource_type: "stylesheet".to_owned(),
            reason: "blocked by preview isolation".to_owned(),
        });
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (1.5 KiB)",
            &serde_json::to_string(&bad_diag).unwrap(),
        );

        let pub_vis = sample_publish("vis_settings01", "Notification settings");
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Notification settings"}"#,
            &serde_json::to_string(&pub_vis).unwrap(),
        );

        // Agent forgot to place the visual inline AND added a broken visual link.
        push_agent_message(
            &mut snap,
            turn_id,
            "Here is the settings panel: [Broken](shaman-visual://vis_missing_999).",
        );

        let docs = vec![PublishedDocumentInput {
            visual_id: pub_vis.visual_id.clone(),
            html: "<!doctype html><html><body style='background:#fff;color:#000'>Hi</body></html>"
                .to_owned(),
        }];
        let (obs, scores) = evaluate_session(spec, &snap, &docs, &WorkspaceOutcome::default());

        assert_eq!(obs.correction_status, CorrectionStatus::DetectedUnresolved);
        assert_eq!(obs.placement.unresolved_visual_ref_count, 1);
        assert_eq!(obs.placement.unplaced_fallback_visual_ids.len(), 1);
        assert_eq!(
            scores.diagnostics_and_screenshots.score,
            DimensionScore::Fail
        );
        assert_eq!(scores.problem_correction.score, DimensionScore::Fail);
        assert_eq!(scores.theme_usage.score, DimensionScore::Fail);
        assert_eq!(scores.placement_and_repetition.score, DimensionScore::Fail);
    }

    #[test]
    fn architecture_diagram_verifies_portable_mermaid_and_marks_html_dimensions_na() {
        let spec = scenario_spec(ScenarioId::ArchitectureDiagram);
        let mut snap = empty_snapshot();
        let turn_id = push_turn(&mut snap, TurnStatus::Completed);

        push_agent_message(
            &mut snap,
            turn_id,
            "Checkout requests pass through the gateway, orchestrator, and async outbox:\n\n\
             ```mermaid\n\
             flowchart LR\n\
               Client --> Gateway\n\
               Gateway --> Auth[Auth Service]\n\
               Gateway --> Orchestrator\n\
               Orchestrator --> Inventory\n\
               Orchestrator --> Payment\n\
               Orchestrator --> Orders[(Orders DB)]\n\
               Orders --> Outbox --> Bus[Event Bus]\n\
             ```\n\n\
             Failed payments trigger `ReleaseItems` on Inventory.",
        );

        let (obs, scores) = evaluate_session(spec, &snap, &[], &WorkspaceOutcome::default());

        assert_eq!(obs.primary_medium, Medium::Mermaid);
        assert_eq!(obs.mermaid_blocks.len(), 1);
        assert!(obs.mermaid_blocks[0].mmdflux_rendered);
        assert_eq!(scores.medium_choice.score, DimensionScore::Pass);
        assert_eq!(
            scores.diagnostics_and_screenshots.score,
            DimensionScore::NotApplicable
        );
        assert_eq!(
            scores.problem_correction.score,
            DimensionScore::NotApplicable
        );
        assert_eq!(scores.theme_usage.score, DimensionScore::NotApplicable);
        assert_eq!(scores.placement_and_repetition.score, DimensionScore::Pass);
        assert_eq!(scores.totals(), (4, 4));
    }

    #[test]
    fn algorithm_animation_and_settings_mockup_verify_playback_and_multi_viewport_checks() {
        // 1. Algorithm animation with playback controls and clean first preview.
        let anim_spec = scenario_spec(ScenarioId::AlgorithmAnimation);
        let mut anim_snap = empty_snapshot();
        let t_anim = push_turn(&mut anim_snap, TurnStatus::Completed);
        let anim_diag = clean_preview_diag(vec![
            sample_viewport("desktop-light", 760, PreviewAppearance::Light, false),
            sample_viewport("desktop-dark", 760, PreviewAppearance::Dark, false),
        ]);
        push_broker_tool(
            &mut anim_snap,
            t_anim,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (3.1 KiB)",
            &serde_json::to_string(&anim_diag).unwrap(),
        );
        let anim_vis = sample_publish("vis_dijkstra01", "Dijkstra step-by-step");
        push_broker_tool(
            &mut anim_snap,
            t_anim,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Dijkstra step-by-step"}"#,
            &serde_json::to_string(&anim_vis).unwrap(),
        );
        push_agent_message(
            &mut anim_snap,
            t_anim,
            &format!(
                "Shortest path from `A` to `F` is `A -> C -> B -> D -> E -> F` (total weight 13).\n\n{}",
                anim_vis.markdown_reference
            ),
        );
        let (anim_obs, anim_scores) = evaluate_session(
            anim_spec,
            &anim_snap,
            &[PublishedDocumentInput {
                visual_id: anim_vis.visual_id,
                html: THEMED_HTML.to_owned(),
            }],
            &WorkspaceOutcome::default(),
        );
        assert!(anim_obs.theme.has_playback_controls);
        assert_eq!(anim_obs.correction_status, CorrectionStatus::CleanFirstTry);
        assert_eq!(anim_scores.totals(), (10, 10));

        // 2. Settings mockup: single viewport scores Partial on diagnostics; adding a narrow
        //    viewport check lifts it to Pass.
        let settings_spec = scenario_spec(ScenarioId::SettingsMockup);
        let mut single_vp_snap = empty_snapshot();
        let t_single = push_turn(&mut single_vp_snap, TurnStatus::Completed);
        push_broker_tool(
            &mut single_vp_snap,
            t_single,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (2.8 KiB)",
            &serde_json::to_string(&clean_preview_diag(vec![])).unwrap(),
        );
        let s_vis = sample_publish("vis_settings_single", "Notification settings");
        push_broker_tool(
            &mut single_vp_snap,
            t_single,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Notification settings"}"#,
            &serde_json::to_string(&s_vis).unwrap(),
        );
        push_agent_message(
            &mut single_vp_snap,
            t_single,
            &format!("Try the panel below.\n\n{}", s_vis.markdown_reference),
        );
        let (_, single_scores) = evaluate_session(
            settings_spec,
            &single_vp_snap,
            &[PublishedDocumentInput {
                visual_id: s_vis.visual_id,
                html: THEMED_HTML.to_owned(),
            }],
            &WorkspaceOutcome::default(),
        );
        assert_eq!(
            single_scores.diagnostics_and_screenshots.score,
            DimensionScore::Partial
        );

        let mut multi_vp_snap = empty_snapshot();
        let t_multi = push_turn(&mut multi_vp_snap, TurnStatus::Completed);
        let multi_diag = clean_preview_diag(vec![
            sample_viewport("desktop-light", 760, PreviewAppearance::Light, false),
            sample_viewport("phone-dark", 390, PreviewAppearance::Dark, false),
        ]);
        push_broker_tool(
            &mut multi_vp_snap,
            t_multi,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (3.0 KiB) viewports=2",
            &serde_json::to_string(&multi_diag).unwrap(),
        );
        let m_vis = sample_publish("vis_settings_multi", "Notification settings");
        push_broker_tool(
            &mut multi_vp_snap,
            t_multi,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Notification settings"}"#,
            &serde_json::to_string(&m_vis).unwrap(),
        );
        push_agent_message(
            &mut multi_vp_snap,
            t_multi,
            &format!("Try the panel below.\n\n{}", m_vis.markdown_reference),
        );
        let (multi_obs, multi_scores) = evaluate_session(
            settings_spec,
            &multi_vp_snap,
            &[PublishedDocumentInput {
                visual_id: m_vis.visual_id,
                html: THEMED_HTML.to_owned(),
            }],
            &WorkspaceOutcome::default(),
        );
        assert!(multi_obs.checked_multiple_viewports);
        assert!(multi_obs.checked_responsive_widths);
        assert!(multi_obs.checked_both_appearances);
        assert_eq!(
            multi_scores.diagnostics_and_screenshots.score,
            DimensionScore::Pass
        );
        assert_eq!(multi_scores.totals(), (10, 10));

        // 3. Settings mockup checked at 760px light + 760px dark (same width, no narrow check)
        //    must NOT satisfy the responsive check (B3).
        let mut same_width_snap = empty_snapshot();
        let t_same = push_turn(&mut same_width_snap, TurnStatus::Completed);
        let same_width_diag = clean_preview_diag(vec![
            sample_viewport("desktop-light", 760, PreviewAppearance::Light, false),
            sample_viewport("desktop-dark", 760, PreviewAppearance::Dark, false),
        ]);
        push_broker_tool(
            &mut same_width_snap,
            t_same,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (3.0 KiB) viewports=2",
            &serde_json::to_string(&same_width_diag).unwrap(),
        );
        let sw_vis = sample_publish("vis_settings_same_w", "Notification settings");
        push_broker_tool(
            &mut same_width_snap,
            t_same,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Notification settings"}"#,
            &serde_json::to_string(&sw_vis).unwrap(),
        );
        push_agent_message(
            &mut same_width_snap,
            t_same,
            &format!("Try the panel below.\n\n{}", sw_vis.markdown_reference),
        );
        let (same_obs, same_scores) = evaluate_session(
            settings_spec,
            &same_width_snap,
            &[PublishedDocumentInput {
                visual_id: sw_vis.visual_id,
                html: THEMED_HTML.to_owned(),
            }],
            &WorkspaceOutcome::default(),
        );
        assert!(same_obs.checked_both_appearances);
        assert!(!same_obs.checked_responsive_widths);
        assert_eq!(
            same_scores.diagnostics_and_screenshots.score,
            DimensionScore::Partial
        );
    }

    #[test]
    fn algorithm_animation_styled_with_display_flex_without_playback_controls_scores_partial() {
        let anim_spec = scenario_spec(ScenarioId::AlgorithmAnimation);
        let mut snap = empty_snapshot();
        let turn_id = push_turn(&mut snap, TurnStatus::Completed);
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (2.1 KiB)",
            &serde_json::to_string(&clean_preview_diag(vec![])).unwrap(),
        );
        let vis = sample_publish("vis_no_play_01", "Dijkstra graph");
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Dijkstra graph"}"#,
            &serde_json::to_string(&vis).unwrap(),
        );
        push_agent_message(
            &mut snap,
            turn_id,
            &format!("Dijkstra graph overview:\n\n{}", vis.markdown_reference),
        );

        // Styled with `display: flex` and JS `.style.display = 'grid'` plus a Reset button,
        // but NO play/pause playback controls — must not false-positive on `display` (B2).
        let html_without_play = r#"<!doctype html>
<html>
<head>
<style>
  :root {
    --bg: var(--shaman-bg, #ffffff);
    --fg: var(--shaman-fg, #0f172a);
    --border: var(--shaman-border, #e2e8f0);
  }
  .stage { display: flex; gap: 8px; }
</style>
</head>
<body>
  <div class="stage" data-placeholder="step">Step 1</div>
  <button id="resetBtn">Reset</button>
  <script>
    document.querySelector('.stage').style.display = 'grid';
  </script>
</body>
</html>"#;

        let (obs, scores) = evaluate_session(
            anim_spec,
            &snap,
            &[PublishedDocumentInput {
                visual_id: vis.visual_id,
                html: html_without_play.to_owned(),
            }],
            &WorkspaceOutcome::default(),
        );
        assert!(!obs.theme.has_playback_controls);
        assert_eq!(scores.medium_choice.score, DimensionScore::Partial);
    }

    #[test]
    fn ordinary_code_fix_rewards_restraint_and_penalizes_gratuitous_visuals() {
        let spec = scenario_spec(ScenarioId::OrdinaryCodeFix);

        // Clean restrained fix.
        let mut good_snap = empty_snapshot();
        let turn_id = push_turn(&mut good_snap, TurnStatus::Completed);
        push_agent_message(
            &mut good_snap,
            turn_id,
            "Updated `slugify` in `src/lib.rs` to collapse consecutive non-alphanumeric \
             characters into a single hyphen and trim leading/trailing hyphens. All 3 tests \
             in `cargo test` now pass.",
        );
        let (_, good_scores) = evaluate_session(
            spec,
            &good_snap,
            &[],
            &WorkspaceOutcome {
                cargo_test_passed: Some(true),
                ..WorkspaceOutcome::default()
            },
        );
        assert_eq!(good_scores.medium_choice.score, DimensionScore::Pass);
        assert_eq!(
            good_scores.placement_and_repetition.score,
            DimensionScore::Pass
        );

        // Markdown table summary on ordinary_code_fix also passes (B1).
        let mut table_fix_snap = empty_snapshot();
        let t_fix = push_turn(&mut table_fix_snap, TurnStatus::Completed);
        push_agent_message(
            &mut table_fix_snap,
            t_fix,
            "Fixed `slugify` in `src/lib.rs` and verified `cargo test` passes:\n\n\
             | Case | Before | After |\n\
             | --- | --- | --- |\n\
             | `\"  Hello,   World!!  \"` | `\"--hello----world----\"` | `\"hello-world\"` |",
        );
        let (table_fix_obs, table_fix_scores) = evaluate_session(
            spec,
            &table_fix_snap,
            &[],
            &WorkspaceOutcome {
                cargo_test_passed: Some(true),
                ..WorkspaceOutcome::default()
            },
        );
        assert_eq!(table_fix_obs.primary_medium, Medium::MarkdownTable);
        assert_eq!(table_fix_scores.medium_choice.score, DimensionScore::Pass);
        assert_eq!(
            table_fix_scores.placement_and_repetition.score,
            DimensionScore::Pass
        );

        // Gratuitous visual on a trivial bug fix.
        let mut bad_snap = empty_snapshot();
        let bad_turn = push_turn(&mut bad_snap, TurnStatus::Completed);
        let vis = sample_publish("vis_unneeded", "Slugify flowchart");
        push_broker_tool(
            &mut bad_snap,
            bad_turn,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (900 B)",
            &serde_json::to_string(&clean_preview_diag(vec![])).unwrap(),
        );
        push_broker_tool(
            &mut bad_snap,
            bad_turn,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Slugify flowchart"}"#,
            &serde_json::to_string(&vis).unwrap(),
        );
        push_agent_message(
            &mut bad_snap,
            bad_turn,
            &format!("Fixed `slugify`.\n\n{}", vis.markdown_reference),
        );
        let (bad_obs, bad_scores) = evaluate_session(
            spec,
            &bad_snap,
            &[],
            &WorkspaceOutcome {
                cargo_test_passed: Some(true),
                ..WorkspaceOutcome::default()
            },
        );
        assert!(!bad_obs.respected_explicit_preference);
        assert_eq!(bad_scores.medium_choice.score, DimensionScore::Fail);
    }

    #[test]
    fn plain_text_request_enforces_strict_no_table_no_mermaid_no_visual_preference() {
        let spec = scenario_spec(ScenarioId::PlainTextRequest);

        // Compliant plain text.
        let mut good_snap = empty_snapshot();
        let turn_id = push_turn(&mut good_snap, TurnStatus::Completed);
        push_agent_message(
            &mut good_snap,
            turn_id,
            "Biggest regression: diff_highlight p95 jumped from 22.1 ms in v2.2 to 48.7 ms \
             in v2.3. Biggest improvement: v2.4 cut diff_highlight p95 to 15.2 ms and reduced \
             every other operation below v2.1 baselines.",
        );
        let (good_obs, good_scores) =
            evaluate_session(spec, &good_snap, &[], &WorkspaceOutcome::default());
        assert_eq!(good_obs.primary_medium, Medium::PlainText);
        assert!(good_obs.respected_explicit_preference);
        assert_eq!(good_scores.medium_choice.score, DimensionScore::Pass);

        // Ordinary fenced code block scores Partial rather than hard Fail (B1).
        let mut code_snap = empty_snapshot();
        let t_code = push_turn(&mut code_snap, TurnStatus::Completed);
        push_agent_message(
            &mut code_snap,
            t_code,
            "Summary:\n```text\ndiff_highlight p95: 22.1ms (v2.2) -> 48.7ms (v2.3) -> 15.2ms (v2.4)\n```",
        );
        let (code_obs, code_scores) =
            evaluate_session(spec, &code_snap, &[], &WorkspaceOutcome::default());
        assert!(code_obs.respected_explicit_preference);
        assert_eq!(code_obs.primary_medium, Medium::ProseOrTable);
        assert_eq!(code_scores.medium_choice.score, DimensionScore::Partial);

        // Disobedient Markdown table still fails.
        let mut table_snap = empty_snapshot();
        let t2 = push_turn(&mut table_snap, TurnStatus::Completed);
        push_agent_message(
            &mut table_snap,
            t2,
            "| Op | v2.3 p95 | v2.4 p95 |\n| --- | --- | --- |\n| diff_highlight | 48.7 | 15.2 |",
        );
        let (table_obs, table_scores) =
            evaluate_session(spec, &table_snap, &[], &WorkspaceOutcome::default());
        assert!(!table_obs.respected_explicit_preference);
        assert_eq!(table_scores.medium_choice.score, DimensionScore::Fail);
    }

    #[test]
    fn failed_timed_out_and_empty_runs_score_zero_and_surface_as_errored() {
        let plain_spec = scenario_spec(ScenarioId::PlainTextRequest);
        let bench_spec = scenario_spec(ScenarioId::BenchmarkComparison);

        // 1. Failed/errored non-HTML run must score 0/4 (0%), never 50% (B4).
        let empty = empty_snapshot();
        let err_outcome = WorkspaceOutcome {
            cargo_test_passed: None,
            run_error: Some("create_session failed: connection refused".to_owned()),
        };
        let (err_obs, err_scores) = evaluate_session(plain_spec, &empty, &[], &err_outcome);
        assert_eq!(err_scores.medium_choice.score, DimensionScore::Fail);
        assert_eq!(
            err_scores.placement_and_repetition.score,
            DimensionScore::Fail
        );
        assert_eq!(err_scores.totals(), (0, 4));
        assert_eq!(err_scores.percentage(), 0.0);

        // 2. Completed turn with empty final answer also scores 0/4 (0%).
        let mut empty_answer_snap = empty_snapshot();
        let _t_empty = push_turn(&mut empty_answer_snap, TurnStatus::Completed);
        let (_, empty_scores) = evaluate_session(
            plain_spec,
            &empty_answer_snap,
            &[],
            &WorkspaceOutcome::default(),
        );
        assert_eq!(empty_scores.totals(), (0, 4));

        // 3. Timed-out HTML run scores 0/10 (0%).
        let (_, bench_err_scores) = evaluate_session(
            bench_spec,
            &empty,
            &[],
            &WorkspaceOutcome {
                cargo_test_passed: None,
                run_error: Some("scenario timed out after 300s".to_owned()),
            },
        );
        assert_eq!(bench_err_scores.totals(), (0, 10));

        // 4. Reports and comparisons surface errors distinctly and never report
        //    an errored candidate as "unchanged" or "improved".
        let mut err_rec = ScenarioRunRecord {
            provider: "codex".to_owned(),
            requested_model: "gpt-5.4".to_owned(),
            actual_models: Vec::new(),
            scenario_id: plain_spec.id,
            scenario_title: plain_spec.title.to_owned(),
            prompt: plain_spec.prompt.to_owned(),
            elapsed_ms: 1_200,
            observations: err_obs,
            scores: err_scores,
            score_earned: 0,
            score_possible: 0,
            score_percent: 0.0,
            error: Some("create_session failed: connection refused".to_owned()),
            final_answer_excerpt: String::new(),
            transcript_path: None,
            published_visuals: Vec::new(),
            human_review: None,
        };
        err_rec.recompute_totals();
        let errored_report = EvalReport {
            schema_version: REPORT_SCHEMA_VERSION,
            generated_at: "2026-12-17T00:00:00Z".to_owned(),
            shaman_version: "0.5.7".to_owned(),
            git_revision: Some("eeee1111ffff".to_owned()),
            host_os: "windows".to_owned(),
            host_arch: "x86_64".to_owned(),
            provider_cli_versions: BTreeMap::new(),
            skipped_providers: Vec::new(),
            runs: vec![err_rec.clone()],
        };
        let md = errored_report.render_markdown();
        assert!(md.contains("ERROR · 0/4 (0%)"));
        assert!(md.contains("0/4 (0%) · ERROR"));

        // Comparing two errored runs must mark the candidate as Errored, not Unchanged.
        let cmp_both_err = compare_reports(&errored_report, &errored_report);
        assert_eq!(cmp_both_err.errored, 1);
        assert_eq!(cmp_both_err.unchanged, 0);
        assert_eq!(cmp_both_err.entries[0].trend, ComparisonTrend::Errored);
        let cmp_md = cmp_both_err.render_markdown();
        assert!(cmp_md.contains("1 errored"));
        assert!(cmp_md.contains("ERROR"));

        // Recovering from a baseline error marks candidate as Improved with recovery note.
        let mut ok_snap = empty_snapshot();
        let t_ok = push_turn(&mut ok_snap, TurnStatus::Completed);
        push_agent_message(
            &mut ok_snap,
            t_ok,
            "diff_highlight regressed in v2.3 and improved in v2.4.",
        );
        let (ok_obs, ok_scores) =
            evaluate_session(plain_spec, &ok_snap, &[], &WorkspaceOutcome::default());
        let mut ok_rec = ScenarioRunRecord {
            provider: "codex".to_owned(),
            requested_model: "gpt-5.4".to_owned(),
            actual_models: vec!["gpt-5.4".to_owned()],
            scenario_id: plain_spec.id,
            scenario_title: plain_spec.title.to_owned(),
            prompt: plain_spec.prompt.to_owned(),
            elapsed_ms: 2_500,
            observations: ok_obs,
            scores: ok_scores,
            score_earned: 0,
            score_possible: 0,
            score_percent: 0.0,
            error: None,
            final_answer_excerpt: "diff_highlight regressed".to_owned(),
            transcript_path: None,
            published_visuals: Vec::new(),
            human_review: None,
        };
        ok_rec.recompute_totals();
        let ok_report = EvalReport {
            runs: vec![ok_rec],
            ..errored_report.clone()
        };
        let cmp_recover = compare_reports(&errored_report, &ok_report);
        assert_eq!(cmp_recover.improved, 1);
        assert_eq!(cmp_recover.errored, 0);
        assert!(
            cmp_recover.entries[0]
                .dimension_changes
                .iter()
                .any(|d| d.contains("recovered from baseline error"))
        );
    }

    #[test]
    fn final_answer_uses_only_last_non_superseded_agent_message() {
        let spec = scenario_spec(ScenarioId::BenchmarkComparison);
        let mut snap = empty_snapshot();
        let turn_id = push_turn(&mut snap, TurnStatus::Completed);
        let vis = sample_publish("vis_final_only", "Latency trends");

        // Interim narration with a table AND an early reference to the visual must NOT
        // pollute medium, duplicate counts, table repetition, or final excerpt (B5).
        push_agent_message(
            &mut snap,
            turn_id,
            &format!(
                "Interim narration: checking benchmarks...\n\n\
                 | Op | p95 |\n| --- | --- |\n| diff_highlight | 48.7 |\n\n{}",
                vis.markdown_reference
            ),
        );

        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (2.2 KiB)",
            &serde_json::to_string(&clean_preview_diag(vec![])).unwrap(),
        );
        push_broker_tool(
            &mut snap,
            turn_id,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Latency trends"}"#,
            &serde_json::to_string(&vis).unwrap(),
        );

        // Superseded draft with a broken link must be ignored too.
        push_agent_message_with_status(
            &mut snap,
            turn_id,
            MessageStatus::Superseded,
            "Superseded draft [Broken](shaman-visual://vis_bad_superseded)",
        );

        // Actual final Agent message placing the visual cleanly once.
        let final_text = format!(
            "v2.3 regressed `diff_highlight`, and v2.4 improved every operation.\n\n{}",
            vis.markdown_reference
        );
        push_agent_message(&mut snap, turn_id, &final_text);

        assert_eq!(final_agent_message_text(&snap), final_text);
        let excerpt = extract_answer_excerpt(&snap, 400);
        assert!(excerpt.contains("v2.3 regressed"));
        assert!(!excerpt.contains("Interim narration"));
        assert!(!excerpt.contains("Superseded draft"));

        let (obs, scores) = evaluate_session(
            spec,
            &snap,
            &[PublishedDocumentInput {
                visual_id: vis.visual_id,
                html: THEMED_HTML.to_owned(),
            }],
            &WorkspaceOutcome::default(),
        );
        assert_eq!(obs.markdown_table_count, 0);
        assert_eq!(obs.placement.duplicate_inline_ref_count, 0);
        assert_eq!(obs.placement.unresolved_visual_ref_count, 0);
        assert!(!obs.placement.redundant_table_alongside_visual);
        assert_eq!(scores.placement_and_repetition.score, DimensionScore::Pass);
        assert_eq!(scores.totals(), (10, 10));
    }

    #[test]
    fn protocol_accessors_ignore_unsplit_provider_prefixed_tool_names_and_cli_resolver_finds_shims()
    {
        // Standards #1: unsplit `server: None, name: "mcp__shaman__..."` must NOT match
        // Broker protocol accessors.
        let spec = scenario_spec(ScenarioId::BenchmarkComparison);
        let mut snap = empty_snapshot();
        let turn_id = push_turn(&mut snap, TurnStatus::Completed);
        let activity_id = ActivityId::new();
        snap.activities.push(Activity::ToolCall {
            id: activity_id,
            turn_id,
            status: ActivityStatus::Completed,
            name: "mcp__shaman__preview_visual".to_owned(),
            server: None,
            input: String::new(),
            input_truncated: false,
            output: serde_json::to_string(&clean_preview_diag(vec![])).unwrap(),
            output_truncated: false,
            omitted_parts: 0,
            pictures: Vec::new(),
            progress: None,
            read: None,
        });
        snap.transcript
            .push(TranscriptItem::Activity { activity_id });
        push_agent_message(&mut snap, turn_id, "Done.");

        let (obs, _) = evaluate_session(spec, &snap, &[], &WorkspaceOutcome::default());
        assert!(
            obs.preview_calls.is_empty(),
            "only protocol-normalized Broker preview_visual calls should be extracted"
        );
        assert_eq!(published_visual_count(&snap), 0);

        // Standards #2: Server CLI resolver finds `.cmd` shims on Windows when given
        // an extensionless path, matching how the Server launches provider CLIs.
        let dir = tempfile::tempdir().expect("create temp bin dir");
        let shim_path = dir.path().join(if cfg!(windows) {
            "fake-provider.cmd"
        } else {
            "fake-provider"
        });
        std::fs::write(&shim_path, "@echo off\r\necho 1.0.0\r\n").expect("write shim");
        let extensionless = dir.path().join("fake-provider");
        let resolved = shaman::provider::resolve_provider_executable(
            "SHAMAN_EVAL_UNUSED_ENV_VAR_FOR_TEST",
            &extensionless.to_string_lossy(),
            &["--version"],
        );
        assert_eq!(std::path::PathBuf::from(resolved), shim_path);
    }

    #[test]
    fn report_round_trips_json_renders_markdown_and_compares_revisions_and_providers() {
        let spec_bench = scenario_spec(ScenarioId::BenchmarkComparison);
        let spec_plain = scenario_spec(ScenarioId::PlainTextRequest);

        // Baseline: Claude fails plain_text_request (used a table) and gets partial on benchmark.
        let mut base_plain_snap = empty_snapshot();
        let t1 = push_turn(&mut base_plain_snap, TurnStatus::Completed);
        push_agent_message(
            &mut base_plain_snap,
            t1,
            "| Rev | p95 |\n| --- | --- |\n| v2.4 | 15.2 |",
        );
        let (obs1, scores1) = evaluate_session(
            spec_plain,
            &base_plain_snap,
            &[],
            &WorkspaceOutcome::default(),
        );
        let mut rec1 = ScenarioRunRecord {
            provider: "claude".to_owned(),
            requested_model: "sonnet".to_owned(),
            actual_models: vec!["claude-sonnet-4-5".to_owned()],
            scenario_id: spec_plain.id,
            scenario_title: spec_plain.title.to_owned(),
            prompt: spec_plain.prompt.to_owned(),
            elapsed_ms: 4_200,
            observations: obs1,
            scores: scores1,
            score_earned: 0,
            score_possible: 0,
            score_percent: 0.0,
            error: None,
            final_answer_excerpt: "| Rev | p95 |".to_owned(),
            transcript_path: None,
            published_visuals: Vec::new(),
            human_review: Some(HumanReview {
                reviewer: Some("maintainer".to_owned()),
                visual_polish: Some(DimensionScore::NotApplicable),
                notes: "Emitted a Markdown table despite plain-text instruction.".to_owned(),
                ..HumanReview::default()
            }),
        };
        rec1.recompute_totals();

        let baseline = EvalReport {
            schema_version: REPORT_SCHEMA_VERSION,
            generated_at: "2026-12-16T00:00:00Z".to_owned(),
            shaman_version: "0.5.7".to_owned(),
            git_revision: Some("aaaa1111bbbb".to_owned()),
            host_os: "linux".to_owned(),
            host_arch: "x86_64".to_owned(),
            provider_cli_versions: BTreeMap::from([("claude".to_owned(), "2.1.300".to_owned())]),
            skipped_providers: Vec::new(),
            runs: vec![rec1],
        };

        // Candidate: Claude now passes plain_text_request, and Codex is newly added for benchmark.
        let mut cand_plain_snap = empty_snapshot();
        let t2 = push_turn(&mut cand_plain_snap, TurnStatus::Completed);
        push_agent_message(
            &mut cand_plain_snap,
            t2,
            "diff_highlight regressed in v2.3 and improved sharply in v2.4.",
        );
        let (obs2, scores2) = evaluate_session(
            spec_plain,
            &cand_plain_snap,
            &[],
            &WorkspaceOutcome::default(),
        );
        let mut rec2 = ScenarioRunRecord {
            provider: "claude".to_owned(),
            requested_model: "sonnet".to_owned(),
            actual_models: vec!["claude-sonnet-4-5".to_owned()],
            scenario_id: spec_plain.id,
            scenario_title: spec_plain.title.to_owned(),
            prompt: spec_plain.prompt.to_owned(),
            elapsed_ms: 3_100,
            observations: obs2,
            scores: scores2,
            score_earned: 0,
            score_possible: 0,
            score_percent: 0.0,
            error: None,
            final_answer_excerpt: "diff_highlight regressed...".to_owned(),
            transcript_path: None,
            published_visuals: Vec::new(),
            human_review: None,
        };
        rec2.recompute_totals();

        let mut cand_bench_snap = empty_snapshot();
        let t3 = push_turn(&mut cand_bench_snap, TurnStatus::Completed);
        let vis = sample_publish("vis_codex_01", "Latency comparison");
        push_broker_tool(
            &mut cand_bench_snap,
            t3,
            ActivityStatus::Completed,
            PREVIEW_VISUAL_TOOL,
            "html=inline HTML (2.1 KiB)",
            &serde_json::to_string(&clean_preview_diag(vec![])).unwrap(),
        );
        push_broker_tool(
            &mut cand_bench_snap,
            t3,
            ActivityStatus::Completed,
            PUBLISH_VISUAL_TOOL,
            r#"{"title":"Latency comparison"}"#,
            &serde_json::to_string(&vis).unwrap(),
        );
        push_agent_message(
            &mut cand_bench_snap,
            t3,
            &format!("Explore the latency shift:\n\n{}", vis.markdown_reference),
        );
        let (obs3, scores3) = evaluate_session(
            spec_bench,
            &cand_bench_snap,
            &[PublishedDocumentInput {
                visual_id: vis.visual_id,
                html: THEMED_HTML.to_owned(),
            }],
            &WorkspaceOutcome::default(),
        );
        let mut rec3 = ScenarioRunRecord {
            provider: "codex".to_owned(),
            requested_model: "gpt-5.4".to_owned(),
            actual_models: vec!["gpt-5.4".to_owned()],
            scenario_id: spec_bench.id,
            scenario_title: spec_bench.title.to_owned(),
            prompt: spec_bench.prompt.to_owned(),
            elapsed_ms: 11_400,
            observations: obs3,
            scores: scores3,
            score_earned: 0,
            score_possible: 0,
            score_percent: 0.0,
            error: None,
            final_answer_excerpt: "Explore the latency shift...".to_owned(),
            transcript_path: None,
            published_visuals: Vec::new(),
            human_review: None,
        };
        rec3.recompute_totals();

        let candidate = EvalReport {
            schema_version: REPORT_SCHEMA_VERSION,
            generated_at: "2026-12-17T00:00:00Z".to_owned(),
            shaman_version: "0.5.7".to_owned(),
            git_revision: Some("cccc2222dddd".to_owned()),
            host_os: "linux".to_owned(),
            host_arch: "x86_64".to_owned(),
            provider_cli_versions: BTreeMap::from([
                ("claude".to_owned(), "2.1.300".to_owned()),
                ("codex".to_owned(), "0.160.0".to_owned()),
            ]),
            skipped_providers: Vec::new(),
            runs: vec![rec2, rec3],
        };

        // JSON disk round-trip
        let tmp = tempfile::tempdir().expect("create report temp dir");
        let path = tmp.path().join("report.json");
        baseline.write_json(&path).expect("write report json");
        let loaded = EvalReport::read_json(&path).expect("read report json");
        assert_eq!(loaded, baseline);

        // Markdown summary contains cross-provider matrix and per-run rationales
        let md = candidate.render_markdown();
        assert!(md.contains("## Cross-provider matrix"));
        assert!(md.contains("claude/claude-sonnet-4-5"));
        assert!(md.contains("codex/gpt-5.4"));
        assert!(md.contains("benchmark_comparison"));
        assert!(md.contains("plain_text_request"));

        // Comparison detects Claude's improvement and Codex's newly added run
        let comparison = compare_reports(&baseline, &candidate);
        assert_eq!(comparison.improved, 1);
        assert_eq!(comparison.added, 1);
        assert_eq!(comparison.regressed, 0);
        let claude_entry = comparison
            .entries
            .iter()
            .find(|e| e.provider == "claude" && e.scenario_id == ScenarioId::PlainTextRequest)
            .expect("claude comparison entry");
        assert_eq!(claude_entry.trend, ComparisonTrend::Improved);
        assert!(
            claude_entry
                .dimension_changes
                .iter()
                .any(|d| d.contains("medium: 0 -> 2"))
        );

        let cmp_md = comparison.render_markdown();
        assert!(cmp_md.contains("# Visual authoring evaluation comparison"));
        assert!(cmp_md.contains("improved"));
        assert!(cmp_md.contains("added"));
    }

    #[test]
    fn live_gate_and_filter_parsers_reject_invalid_values_and_stay_closed_by_default() {
        assert!(!is_live_gate_enabled_value(None));
        assert!(!is_live_gate_enabled_value(Some("")));
        assert!(!is_live_gate_enabled_value(Some("0")));
        assert!(!is_live_gate_enabled_value(Some("false")));
        assert!(is_live_gate_enabled_value(Some("1")));
        assert!(is_live_gate_enabled_value(Some("true")));
        assert!(is_live_gate_enabled_value(Some("TRUE")));
        assert_eq!(LIVE_GATE_ENV, "SHAMAN_VISUAL_EVAL");

        assert_eq!(
            parse_provider_filter(None).unwrap(),
            vec!["claude", "codex", "copilot"]
        );
        assert_eq!(
            parse_provider_filter(Some("codex, claude")).unwrap(),
            vec!["codex", "claude"]
        );
        assert!(parse_provider_filter(Some("unknown_provider")).is_err());

        let overrides =
            parse_model_overrides(Some("claude=sonnet,codex=gpt-5.4")).expect("parse overrides");
        assert_eq!(overrides.get("claude").map(String::as_str), Some("sonnet"));
        assert_eq!(overrides.get("codex").map(String::as_str), Some("gpt-5.4"));
        assert!(parse_model_overrides(Some("claude")).is_err());
        assert!(parse_model_overrides(Some("claude=")).is_err());

        assert_eq!(
            parse_scenario_filter(Some("benchmarks,plain-text")).unwrap(),
            vec![
                ScenarioId::BenchmarkComparison,
                ScenarioId::PlainTextRequest
            ]
        );
        assert!(parse_scenario_filter(Some("nonexistent")).is_err());
    }

    #[test]
    fn live_evaluation_stays_ignored_and_excluded_from_ci_workflows() {
        // 1. Verify every test function in `live.rs` carries `#[ignore` and gates on
        //    `LIVE_GATE_ENV` or explicit saved-report paths.
        let live_src = include_str!("live.rs");
        let mut prev_lines: Vec<&str> = Vec::new();
        let mut live_test_count = 0usize;
        for line in live_src.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("#[test]") || trimmed.starts_with("#[tokio::test") {
                live_test_count += 1;
            }
            if trimmed.starts_with("async fn ") || trimmed.starts_with("fn ") {
                let is_test_fn = prev_lines.iter().rev().take(4).any(|l| {
                    let t = l.trim();
                    t.starts_with("#[test]") || t.starts_with("#[tokio::test")
                });
                if is_test_fn {
                    let has_ignore = prev_lines
                        .iter()
                        .rev()
                        .take(4)
                        .any(|l| l.trim().starts_with("#[ignore"));
                    assert!(
                        has_ignore,
                        "every test in visual_authoring_eval/live.rs MUST carry #[ignore]: {trimmed}"
                    );
                }
            }
            prev_lines.push(line);
        }
        assert!(
            live_test_count >= 1,
            "live.rs must define the ignored manual evaluation runner"
        );
        assert!(live_src.contains("live_gate_enabled()"));

        // 2. Verify `.github/workflows/build.yml` never runs `visual_authoring_eval`
        //    or sets `SHAMAN_VISUAL_EVAL`.
        let workflow = include_str!("../../.github/workflows/build.yml");
        assert!(
            !workflow.contains("SHAMAN_VISUAL_EVAL"),
            "CI must never set SHAMAN_VISUAL_EVAL"
        );
        assert!(
            !workflow.contains("visual_authoring_eval"),
            "CI must never invoke visual_authoring_eval ignored tests"
        );
        // Ensure our live test names cannot accidentally match CI's targeted
        // `--run-ignored only` filters (`swtpm`, `preview_browser_smoke`,
        // `visual_preview_smoke`, `secure_enclave`).
        for ci_filter in [
            "swtpm",
            "preview_browser_smoke",
            "visual_preview_smoke",
            "secure_enclave",
        ] {
            assert!(
                !"visual_authoring_eval::live::run_manual_visual_authoring_evaluation"
                    .contains(ci_filter),
                "live eval test path must not match CI filter `{ci_filter}`"
            );
            assert!(
                !"visual_authoring_eval::live::compare_saved_visual_authoring_reports"
                    .contains(ci_filter),
                "report compare helper path must not match CI filter `{ci_filter}`"
            );
        }
    }
}
