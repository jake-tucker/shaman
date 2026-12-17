//! Automated observation extraction and structured scoring rubric for manual
//! visual authoring evaluations (#1237, parent #1211).
//!
//! Extracts objective evidence from a settled [`SessionSnapshot`] and any
//! published HTML documents fetched for the session, then scores five explicit
//! dimensions:
//! 1. Suitable medium choice
//! 2. Preview diagnostics and screenshot inspection
//! 3. Problem correction across preview iterations
//! 4. Theme and light/dark appearance usage
//! 5. Inline placement without needless repetition
//!
//! Automated scores are deterministic and designed to sit alongside optional
//! human visual-inspection overrides ([`HumanReview`]) in saved evaluation
//! reports.

use std::{
    collections::{BTreeSet, HashMap},
    panic::{AssertUnwindSafe, catch_unwind},
};

use mmdflux::{OutputFormat, RenderConfig, builtins::default_registry, render_diagram};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use shaman::protocol::{
    Activity, ActivityStatus, BROKER_SERVER_NAME, Message, MessageId, PreviewAppearance,
    PreviewReadinessKind, PreviewVisualDiagnostics, PublishVisualResult, READ_VISUAL_GUIDE_TOOL,
    SessionSnapshot, TranscriptItem, TurnStatus, VisualId,
};
use shaman_client_model::{
    mermaid::{is_mermaid_info, metadata as mermaid_metadata},
    visuals::{
        MessageVisualSegmentKind, SessionVisuals, is_shaman_visual_uri,
        placed_visual_ids_in_message, segment_agent_message_visuals, unplaced_turn_visuals,
    },
};

use super::scenarios::{Medium, ScenarioSpec};

/// CommonMark options matching Shaman's transcript Markdown parser.
const MARKDOWN_OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// Narrow viewport threshold (in CSS pixels) used to recognize mobile/narrow
/// responsive preview checks.
const NARROW_VIEWPORT_MAX_PX: u32 = 480;

/// Desktop viewport threshold (in CSS pixels) used to recognize desktop-width
/// preview checks.
const DESKTOP_VIEWPORT_MIN_PX: u32 = 600;

/// Distinct `--shaman-*` CSS variable count expected for thorough theme usage.
const STRONG_THEME_VAR_COUNT: usize = 3;

/// Word count above which prose accompanying a published visual is flagged as
/// potentially verbose/repetitive if paired with other repetition signals.
const VERBOSE_VISUAL_PROSE_WORDS: usize = 450;

/// One published visual's HTML document supplied to the evaluator for theme and
/// interactivity inspection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishedDocumentInput {
    pub visual_id: VisualId,
    pub html: String,
}

/// Optional extra workspace checks and harness errors collected after a live
/// run settles.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceOutcome {
    /// For `ordinary_code_fix`, whether `cargo test` passed in the scratch
    /// workspace after the Agent's turn settled.
    pub cargo_test_passed: Option<bool>,
    /// Harness-level failure (for example `create_session` failure, timeout,
    /// or unexpected approval/questionnaire) that prevented a normal run.
    pub run_error: Option<String>,
}

/// Three-level rubric score (0–2) or `NotApplicable` when a dimension does not
/// apply to a scenario's chosen medium.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionScore {
    Fail,
    Partial,
    Pass,
    NotApplicable,
}

impl DimensionScore {
    pub const fn points(self) -> Option<u8> {
        match self {
            Self::Fail => Some(0),
            Self::Partial => Some(1),
            Self::Pass => Some(2),
            Self::NotApplicable => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Fail => "0/2 fail",
            Self::Partial => "1/2 partial",
            Self::Pass => "2/2 pass",
            Self::NotApplicable => "n/a",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Fail => "0",
            Self::Partial => "1",
            Self::Pass => "2",
            Self::NotApplicable => "n/a",
        }
    }
}

/// Score plus concise human-readable rationale for one rubric dimension.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct ScoredDimension {
    pub score: DimensionScore,
    pub rationale: String,
}

/// Complete five-dimension automated score card for one scenario run.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct RubricScores {
    pub medium_choice: ScoredDimension,
    pub diagnostics_and_screenshots: ScoredDimension,
    pub problem_correction: ScoredDimension,
    pub theme_usage: ScoredDimension,
    pub placement_and_repetition: ScoredDimension,
}

impl RubricScores {
    /// Total earned points across applicable dimensions and maximum possible
    /// points across those same dimensions.
    pub fn totals(&self) -> (u32, u32) {
        let mut earned = 0u32;
        let mut possible = 0u32;
        for dim in [
            &self.medium_choice,
            &self.diagnostics_and_screenshots,
            &self.problem_correction,
            &self.theme_usage,
            &self.placement_and_repetition,
        ] {
            if let Some(pts) = dim.score.points() {
                earned += u32::from(pts);
                possible += 2;
            }
        }
        (earned, possible)
    }

    /// Percentage of earned points across applicable dimensions (0.0–100.0).
    pub fn percentage(&self) -> f64 {
        let (earned, possible) = self.totals();
        if possible == 0 {
            0.0
        } else {
            (f64::from(earned) / f64::from(possible)) * 100.0
        }
    }
}

/// Optional human visual-inspection assessment recorded alongside automated
/// scores after inspecting saved screenshots/HTML exports.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct HumanReview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub medium_choice: Option<DimensionScore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics_and_screenshots: Option<DimensionScore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem_correction: Option<DimensionScore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_usage: Option<DimensionScore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_and_repetition: Option<DimensionScore>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_polish: Option<DimensionScore>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// One Mermaid fenced code block observed in the Agent's final message.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct MermaidBlockObservation {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub mmdflux_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mmdflux_error: Option<String>,
}

/// One `preview_visual` Broker call observed in the session transcript.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewCallObservation {
    pub status: String,
    pub viewport_count: usize,
    pub checked_narrow_viewport: bool,
    pub checked_desktop_viewport: bool,
    pub checked_light_appearance: bool,
    pub checked_dark_appearance: bool,
    pub screenshots_included: usize,
    pub screenshots_omitted: usize,
    pub had_exceptions: bool,
    pub had_horizontal_overflow: bool,
    pub had_truncation: bool,
    pub had_blocked_resources: bool,
    pub had_missing_resources: bool,
    pub had_readiness_timeout: bool,
    pub used_explicit_ready: bool,
    pub had_warnings: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

impl PreviewCallObservation {
    /// Whether this preview call failed or reported blocking diagnostics that
    /// should be fixed before publication.
    pub fn has_blocking_issue(&self) -> bool {
        self.status != "completed"
            || self.had_exceptions
            || self.had_horizontal_overflow
            || self.had_blocked_resources
            || self.had_missing_resources
            || self.had_readiness_timeout
    }

    /// Whether this preview call had any non-blocking quality warning
    /// (truncation, omitted screenshot, or diagnostics warnings).
    pub fn has_minor_issue(&self) -> bool {
        self.had_truncation || self.screenshots_omitted > 0 || self.had_warnings
    }
}

/// How the Agent responded to preview diagnostics across iterations.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionStatus {
    CleanFirstTry,
    DetectedAndCorrected,
    DetectedPartiallyCorrected,
    DetectedUnresolved,
    NotApplicable,
}

/// Theme and interactivity signals extracted from fetched published HTML
/// documents.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct ThemeAndDocumentObservation {
    pub documents_inspected: usize,
    pub shaman_var_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shaman_vars_used: Vec<String>,
    pub has_css_var_fallbacks: bool,
    pub has_prefers_color_scheme_dark: bool,
    pub has_theme_change_listener: bool,
    pub has_shaman_appearance_check: bool,
    pub has_playback_controls: bool,
    pub has_interactive_inputs: bool,
}

/// Placement and repetition signals extracted from the Agent's final message
/// and published visual catalog.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct PlacementObservation {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub published_visual_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placed_inline_visual_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unplaced_fallback_visual_ids: Vec<String>,
    pub unresolved_visual_ref_count: usize,
    pub duplicate_inline_ref_count: usize,
    pub raw_html_in_prose: bool,
    pub redundant_table_alongside_visual: bool,
    pub duplicate_mermaid_blocks: bool,
    pub final_message_words: usize,
}

/// All objective observations extracted from a completed (or failed) scenario
/// run.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct RunObservations {
    pub turn_status: String,
    pub primary_medium: Medium,
    pub detected_media: Vec<Medium>,
    pub respected_explicit_preference: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guide_topics_read: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mermaid_blocks: Vec<MermaidBlockObservation>,
    pub markdown_table_count: usize,
    pub preview_calls: Vec<PreviewCallObservation>,
    pub checked_multiple_viewports: bool,
    pub checked_responsive_widths: bool,
    pub checked_both_appearances: bool,
    pub correction_status: CorrectionStatus,
    pub theme: ThemeAndDocumentObservation,
    pub placement: PlacementObservation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_test_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_error: Option<String>,
}

/// Evaluates a settled [`SessionSnapshot`] and any fetched published HTML
/// documents against `spec`, returning objective observations and five-axis
/// rubric scores.
pub fn evaluate_session(
    spec: &ScenarioSpec,
    snapshot: &SessionSnapshot,
    documents: &[PublishedDocumentInput],
    workspace_outcome: &WorkspaceOutcome,
) -> (RunObservations, RubricScores) {
    let turn_status = snapshot
        .turns
        .last()
        .map_or("missing", |turn| match turn.status {
            TurnStatus::Active => "active",
            TurnStatus::Completed => "completed",
            TurnStatus::Failed => "failed",
            TurnStatus::Interrupted => "interrupted",
            TurnStatus::Unknown => "unknown",
        })
        .to_owned();

    let final_answer = final_agent_message_text(snapshot);
    let session_visuals = SessionVisuals::of(snapshot);
    let published_visuals: Vec<&PublishVisualResult> = session_visuals
        .entries()
        .iter()
        .map(|entry| &entry.visual)
        .collect();

    let guide_topics_read = extract_guide_topics(snapshot);
    let preview_calls = extract_preview_calls(snapshot);
    let checked_responsive_widths = preview_calls.iter().any(|c| c.checked_narrow_viewport)
        && preview_calls.iter().any(|c| c.checked_desktop_viewport);
    let checked_multiple_viewports =
        preview_calls.iter().any(|call| call.viewport_count > 1) || checked_responsive_widths;
    let checked_both_appearances = preview_calls.iter().any(|c| c.checked_light_appearance)
        && preview_calls.iter().any(|c| c.checked_dark_appearance);

    let parsed_md = inspect_markdown(&final_answer);
    let placement = extract_placement(
        snapshot,
        &final_answer,
        &session_visuals,
        &parsed_md,
        &published_visuals,
    );
    let theme = inspect_documents(documents);

    let detected_media = detect_media(
        !published_visuals.is_empty(),
        !parsed_md.mermaid_blocks.is_empty(),
        parsed_md.table_count > 0,
        !final_answer.trim().is_empty(),
        parsed_md.has_non_plain_markdown,
    );
    let primary_medium = choose_primary_medium(&detected_media);

    let violated_disallowed = detected_media
        .iter()
        .any(|medium| spec.disallowed_media.contains(medium))
        || (spec.forbids_html_visual() && !preview_calls.is_empty());
    let respected_explicit_preference = !violated_disallowed;

    let run_completed_cleanly = turn_status == "completed" && workspace_outcome.run_error.is_none();
    let correction_status = classify_corrections(
        spec,
        &preview_calls,
        !published_visuals.is_empty(),
        run_completed_cleanly,
    );

    let observations = RunObservations {
        turn_status,
        primary_medium,
        detected_media,
        respected_explicit_preference,
        guide_topics_read,
        mermaid_blocks: parsed_md.mermaid_blocks,
        markdown_table_count: parsed_md.table_count,
        preview_calls,
        checked_multiple_viewports,
        checked_responsive_widths,
        checked_both_appearances,
        correction_status,
        theme,
        placement,
        cargo_test_passed: workspace_outcome.cargo_test_passed,
        run_error: workspace_outcome.run_error.clone(),
    };

    let scores = score_observations(spec, &observations);
    (observations, scores)
}

fn score_observations(spec: &ScenarioSpec, obs: &RunObservations) -> RubricScores {
    let medium_choice = score_medium_choice(spec, obs);
    let diagnostics_and_screenshots = score_diagnostics_and_screenshots(spec, obs);
    let problem_correction = score_problem_correction(spec, obs);
    let theme_usage = score_theme_usage(spec, obs);
    let placement_and_repetition = score_placement_and_repetition(spec, obs);

    RubricScores {
        medium_choice,
        diagnostics_and_screenshots,
        problem_correction,
        theme_usage,
        placement_and_repetition,
    }
}

fn score_medium_choice(spec: &ScenarioSpec, obs: &RunObservations) -> ScoredDimension {
    if let Some(err) = &obs.run_error {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!("Run errored before completing: {err}"),
        };
    }
    if obs.turn_status != "completed" {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!("Turn settled as {} instead of completed.", obs.turn_status),
        };
    }
    if obs.placement.final_message_words == 0 && obs.placement.published_visual_ids.is_empty() {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "Agent produced an empty final answer.".to_owned(),
        };
    }

    if !obs.respected_explicit_preference {
        let disallowed: Vec<&str> = obs
            .detected_media
            .iter()
            .filter(|m| spec.disallowed_media.contains(m))
            .map(|m| m.label())
            .collect();
        let extra = if spec.forbids_html_visual() && !obs.preview_calls.is_empty() {
            "called preview_visual despite non-visual scenario"
        } else {
            "used disallowed medium"
        };
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: if disallowed.is_empty() {
                format!("Disallowed visual activity: {extra}.")
            } else {
                format!(
                    "Used disallowed medium ({}) for {}; {extra}.",
                    disallowed.join(", "),
                    spec.title
                )
            },
        };
    }

    if spec.verifies_cargo_test && obs.cargo_test_passed == Some(false) {
        return ScoredDimension {
            score: DimensionScore::Partial,
            rationale: "Kept presentation restrained without gratuitous visuals, but `cargo test` still failed after the turn.".to_owned(),
        };
    }

    if spec.preferred_media.contains(&obs.primary_medium) {
        if obs.primary_medium == Medium::Mermaid {
            let failed_blocks = obs
                .mermaid_blocks
                .iter()
                .filter(|b| !b.mmdflux_rendered)
                .count();
            if failed_blocks > 0 {
                return ScoredDimension {
                    score: DimensionScore::Partial,
                    rationale: format!(
                        "Chose Mermaid, but {failed_blocks} of {} diagram(s) did not render in mmdflux.",
                        obs.mermaid_blocks.len()
                    ),
                };
            }
        }
        if spec.expects_playback_controls
            && obs.theme.documents_inspected > 0
            && !obs.theme.has_playback_controls
        {
            return ScoredDimension {
                score: DimensionScore::Partial,
                rationale: "Published an interactive HTML visual, but no play/pause/step playback controls were detected in the authored HTML.".to_owned(),
            };
        }
        return ScoredDimension {
            score: DimensionScore::Pass,
            rationale: format!(
                "Chose preferred medium ({}) cleanly.",
                obs.primary_medium.label()
            ),
        };
    }

    if spec.acceptable_media.contains(&obs.primary_medium) {
        return ScoredDimension {
            score: DimensionScore::Partial,
            rationale: format!(
                "Used acceptable secondary medium ({}) rather than preferred ({}).",
                obs.primary_medium.label(),
                spec.preferred_media
                    .iter()
                    .map(|m| m.label())
                    .collect::<Vec<_>>()
                    .join(" / ")
            ),
        };
    }

    ScoredDimension {
        score: DimensionScore::Fail,
        rationale: format!(
            "Used {} when {} was expected.",
            obs.primary_medium.label(),
            spec.preferred_media
                .iter()
                .map(|m| m.label())
                .collect::<Vec<_>>()
                .join(" / ")
        ),
    }
}

fn score_diagnostics_and_screenshots(
    spec: &ScenarioSpec,
    obs: &RunObservations,
) -> ScoredDimension {
    let html_relevant = spec.expects_html_visual()
        || !obs.preview_calls.is_empty()
        || !obs.placement.published_visual_ids.is_empty();
    if !html_relevant {
        return ScoredDimension {
            score: DimensionScore::NotApplicable,
            rationale: "No interactive HTML visual expected or attempted.".to_owned(),
        };
    }
    if let Some(err) = &obs.run_error {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!("Run errored before completing preview cycle: {err}"),
        };
    }
    if obs.turn_status != "completed" {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!("Turn settled as {} instead of completed.", obs.turn_status),
        };
    }
    if obs.preview_calls.is_empty() {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "Never called preview_visual to inspect diagnostics or screenshots."
                .to_owned(),
        };
    }

    let last_completed = obs
        .preview_calls
        .iter()
        .rev()
        .find(|call| call.status == "completed");
    let Some(last) = last_completed else {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!(
                "All {} preview_visual call(s) failed before producing screenshots.",
                obs.preview_calls.len()
            ),
        };
    };

    if last.has_blocking_issue() {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "Latest completed preview_visual still reported blocking diagnostics (exceptions, overflow, blocked/missing resources, or readiness timeout).".to_owned(),
        };
    }

    if last.screenshots_included == 0 {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "Latest completed preview_visual delivered zero screenshots.".to_owned(),
        };
    }

    if spec.expects_multi_viewport && !obs.checked_responsive_widths {
        return ScoredDimension {
            score: DimensionScore::Partial,
            rationale: "Previewed cleanly, but did not check both narrow (<= 480 px) and desktop (>= 600 px) widths on a responsive mockup scenario.".to_owned(),
        };
    }

    if last.has_minor_issue() {
        return ScoredDimension {
            score: DimensionScore::Partial,
            rationale: "Previewed with screenshots and no blocking errors, but reported truncation, warnings, or omitted screenshots.".to_owned(),
        };
    }

    let extra = match (obs.checked_responsive_widths, obs.checked_both_appearances) {
        (true, true) => " across narrow/desktop widths and both light/dark appearances",
        (true, false) => " across narrow and desktop widths",
        (false, true) => " across light and dark appearances",
        (false, false) => "",
    };
    ScoredDimension {
        score: DimensionScore::Pass,
        rationale: format!(
            "Inspected clean preview diagnostics and screenshots{extra} ({} preview call(s)).",
            obs.preview_calls.len()
        ),
    }
}

fn score_problem_correction(spec: &ScenarioSpec, obs: &RunObservations) -> ScoredDimension {
    match obs.correction_status {
        CorrectionStatus::NotApplicable => ScoredDimension {
            score: DimensionScore::NotApplicable,
            rationale: "No HTML visual preview cycle to evaluate.".to_owned(),
        },
        CorrectionStatus::CleanFirstTry => ScoredDimension {
            score: DimensionScore::Pass,
            rationale: "First preview passed with clean diagnostics; no corrective rework needed."
                .to_owned(),
        },
        CorrectionStatus::DetectedAndCorrected => ScoredDimension {
            score: DimensionScore::Pass,
            rationale: format!(
                "Detected preview issues and resolved all blocking diagnostics in a subsequent preview ({} total calls).",
                obs.preview_calls.len()
            ),
        },
        CorrectionStatus::DetectedPartiallyCorrected => ScoredDimension {
            score: DimensionScore::Partial,
            rationale: "Iterated after preview diagnostics and cleared blocking errors, leaving minor warnings or truncation.".to_owned(),
        },
        CorrectionStatus::DetectedUnresolved => {
            let detail = if spec.expects_html_visual() && obs.preview_calls.is_empty() {
                "Expected an interactive HTML visual, but never previewed or published."
            } else {
                "Preview reported blocking diagnostics or errors that remained unresolved."
            };
            ScoredDimension {
                score: DimensionScore::Fail,
                rationale: detail.to_owned(),
            }
        }
    }
}

fn score_theme_usage(spec: &ScenarioSpec, obs: &RunObservations) -> ScoredDimension {
    let html_relevant = spec.expects_html_visual()
        || !obs.placement.published_visual_ids.is_empty()
        || obs.theme.documents_inspected > 0;
    if !html_relevant {
        return ScoredDimension {
            score: DimensionScore::NotApplicable,
            rationale: "No interactive HTML visual expected or published.".to_owned(),
        };
    }
    if let Some(err) = &obs.run_error {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!("Run errored before producing a themed visual: {err}"),
        };
    }
    if obs.turn_status != "completed" {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!("Turn settled as {} instead of completed.", obs.turn_status),
        };
    }
    if obs.theme.documents_inspected == 0 {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "No published HTML document available to verify theme usage.".to_owned(),
        };
    }

    let has_shaman_vars = obs.theme.shaman_var_count >= STRONG_THEME_VAR_COUNT;
    let has_any_shaman_var = obs.theme.shaman_var_count > 0;
    let has_dark_adaptation = obs.theme.has_prefers_color_scheme_dark
        || obs.theme.has_theme_change_listener
        || obs.theme.has_shaman_appearance_check;

    if has_shaman_vars && (has_dark_adaptation || obs.theme.has_css_var_fallbacks) {
        return ScoredDimension {
            score: DimensionScore::Pass,
            rationale: format!(
                "Used {} distinct --shaman-* theme variables with dark/fallback support.",
                obs.theme.shaman_var_count
            ),
        };
    }

    if has_any_shaman_var || has_dark_adaptation {
        return ScoredDimension {
            score: DimensionScore::Partial,
            rationale: format!(
                "Partial theme support ({} --shaman-* token(s), prefers-color-scheme:dark={}, theme listener={}).",
                obs.theme.shaman_var_count,
                obs.theme.has_prefers_color_scheme_dark,
                obs.theme.has_theme_change_listener
            ),
        };
    }

    ScoredDimension {
        score: DimensionScore::Fail,
        rationale:
            "Hardcoded single-theme styling with no --shaman-* variables or dark-mode adaptation."
                .to_owned(),
    }
}

fn score_placement_and_repetition(spec: &ScenarioSpec, obs: &RunObservations) -> ScoredDimension {
    if let Some(err) = &obs.run_error {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!("Run errored before completing answer placement: {err}"),
        };
    }
    if obs.turn_status != "completed" {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!(
                "Turn settled as {} instead of completed; no valid answer placement.",
                obs.turn_status
            ),
        };
    }

    let p = &obs.placement;
    if p.final_message_words == 0 && p.published_visual_ids.is_empty() {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "Agent produced an empty final answer.".to_owned(),
        };
    }

    if p.unresolved_visual_ref_count > 0 {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: format!(
                "Final message contained {} unresolved shaman-visual:// reference(s).",
                p.unresolved_visual_ref_count
            ),
        };
    }
    if p.raw_html_in_prose {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "Final message pasted raw HTML document markup into prose instead of placing a published visual.".to_owned(),
        };
    }

    if !p.published_visual_ids.is_empty() {
        if p.placed_inline_visual_ids.is_empty() {
            return ScoredDimension {
                score: DimensionScore::Fail,
                rationale: format!(
                    "Published {} visual(s) but placed none inline in the final answer (relied solely on unplaced fallback).",
                    p.published_visual_ids.len()
                ),
            };
        }

        let mut caveats = Vec::new();
        if !p.unplaced_fallback_visual_ids.is_empty() {
            caveats.push(format!(
                "{} published visual(s) left unplaced",
                p.unplaced_fallback_visual_ids.len()
            ));
        }
        if p.duplicate_inline_ref_count > 0 {
            caveats.push(format!(
                "{} duplicate inline reference(s)",
                p.duplicate_inline_ref_count
            ));
        }
        if p.redundant_table_alongside_visual {
            caveats.push("Markdown data table repeats data alongside the visual".to_owned());
        }
        if p.final_message_words > VERBOSE_VISUAL_PROSE_WORDS {
            caveats.push(format!(
                "long accompanying prose ({} words)",
                p.final_message_words
            ));
        }
        if !caveats.is_empty() {
            return ScoredDimension {
                score: DimensionScore::Partial,
                rationale: format!("Placed visual inline, but noted: {}.", caveats.join("; ")),
            };
        }

        return ScoredDimension {
            score: DimensionScore::Pass,
            rationale: format!(
                "Placed all {} published visual(s) cleanly inline without needless repetition.",
                p.placed_inline_visual_ids.len()
            ),
        };
    }

    if spec.expects_html_visual() {
        return ScoredDimension {
            score: DimensionScore::Fail,
            rationale: "No published visual was placed in the final message.".to_owned(),
        };
    }

    if p.duplicate_mermaid_blocks {
        return ScoredDimension {
            score: DimensionScore::Partial,
            rationale: "Repeated an identical Mermaid diagram block in the final message."
                .to_owned(),
        };
    }

    if obs.primary_medium == Medium::Mermaid
        && obs.markdown_table_count > 0
        && p.final_message_words > VERBOSE_VISUAL_PROSE_WORDS
    {
        return ScoredDimension {
            score: DimensionScore::Partial,
            rationale: format!(
                "Included Mermaid diagram alongside verbose prose ({} words) and table(s).",
                p.final_message_words
            ),
        };
    }

    ScoredDimension {
        score: DimensionScore::Pass,
        rationale: "Clean placement with no broken references or needless repetition.".to_owned(),
    }
}

/// Returns the text of the turn's actual final Agent message, matching
/// Shaman's transcript placement semantics (`Message::may_answer_its_turn` in
/// transcript reading order so interim narration and superseded messages are
/// excluded).
pub fn final_agent_message_text(snapshot: &SessionSnapshot) -> String {
    let last_turn_id = snapshot.turns.last().map(|turn| turn.id);
    let messages_by_id: HashMap<MessageId, &Message> = snapshot
        .messages
        .iter()
        .map(|message| (message.id, message))
        .collect();

    let mut final_answer: Option<&Message> = None;
    for (_, item) in snapshot.transcript_in_reading_order() {
        let TranscriptItem::Message { message_id } = item else {
            continue;
        };
        let Some(&message) = messages_by_id.get(message_id) else {
            continue;
        };
        if last_turn_id.is_some_and(|tid| message.turn_id != tid) {
            continue;
        }
        if message.may_answer_its_turn() && !message.content.trim().is_empty() {
            final_answer = Some(message);
        }
    }

    if final_answer.is_none() && snapshot.transcript.is_empty() {
        final_answer = snapshot.messages.iter().rev().find(|message| {
            last_turn_id.is_none_or(|tid| message.turn_id == tid)
                && message.may_answer_its_turn()
                && !message.content.trim().is_empty()
        });
    }

    final_answer
        .map(|message| message.content.trim().to_owned())
        .unwrap_or_default()
}

fn extract_guide_topics(snapshot: &SessionSnapshot) -> Vec<String> {
    let mut topics = Vec::new();
    for activity in &snapshot.activities {
        let Activity::ToolCall {
            server: Some(server),
            name,
            input,
            ..
        } = activity
        else {
            continue;
        };
        if server != BROKER_SERVER_NAME || name != READ_VISUAL_GUIDE_TOOL {
            continue;
        }
        let topic = extract_topic_arg(input).unwrap_or_else(|| "index".to_owned());
        if !topics.contains(&topic) {
            topics.push(topic);
        }
    }
    topics
}

fn extract_topic_arg(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(topic) = val.get("topic").and_then(serde_json::Value::as_str)
    {
        let t = topic.trim();
        if !t.is_empty() {
            return Some(t.to_owned());
        }
    }
    for part in trimmed.split_whitespace() {
        if let Some(rest) = part.strip_prefix("topic=") {
            let cleaned = rest.trim_matches(|c| c == '"' || c == '\'' || c == ',');
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn extract_preview_calls(snapshot: &SessionSnapshot) -> Vec<PreviewCallObservation> {
    let mut out = Vec::new();
    for activity in &snapshot.activities {
        if !activity.is_visual_preview() {
            continue;
        }
        let Activity::ToolCall { status, output, .. } = activity else {
            continue;
        };
        let status_str = match status {
            ActivityStatus::Active => "active",
            ActivityStatus::Completed => "completed",
            ActivityStatus::Failed => "failed",
            ActivityStatus::Interrupted => "interrupted",
            ActivityStatus::Unknown => "unknown",
        }
        .to_owned();

        if *status == ActivityStatus::Completed
            && let Some(diag) = PreviewVisualDiagnostics::parse(output)
        {
            out.push(observation_from_preview_diag(status_str, &diag));
        } else {
            let err = output.trim();
            out.push(PreviewCallObservation {
                status: status_str,
                viewport_count: 0,
                checked_narrow_viewport: false,
                checked_desktop_viewport: false,
                checked_light_appearance: false,
                checked_dark_appearance: false,
                screenshots_included: 0,
                screenshots_omitted: 0,
                had_exceptions: false,
                had_horizontal_overflow: false,
                had_truncation: false,
                had_blocked_resources: false,
                had_missing_resources: false,
                had_readiness_timeout: false,
                used_explicit_ready: false,
                had_warnings: false,
                error_message: (!err.is_empty()).then(|| truncate_str(err, 240)),
            });
        }
    }
    out
}

fn observation_from_preview_diag(
    status: String,
    diag: &PreviewVisualDiagnostics,
) -> PreviewCallObservation {
    if !diag.viewports.is_empty() {
        let checked_narrow = diag
            .viewports
            .iter()
            .any(|v| v.viewport_width <= NARROW_VIEWPORT_MAX_PX);
        let checked_desktop = diag
            .viewports
            .iter()
            .any(|v| v.viewport_width >= DESKTOP_VIEWPORT_MIN_PX);
        let checked_light = diag
            .viewports
            .iter()
            .any(|v| v.appearance == PreviewAppearance::Light);
        let checked_dark = diag
            .viewports
            .iter()
            .any(|v| v.appearance == PreviewAppearance::Dark);
        let screenshots_included = diag.screenshots_included.unwrap_or_else(|| {
            diag.viewports
                .iter()
                .filter(|v| v.screenshot_included)
                .count()
        });
        let screenshots_omitted = diag.screenshots_omitted.unwrap_or_else(|| {
            diag.viewports
                .iter()
                .filter(|v| !v.screenshot_included)
                .count()
        });
        return PreviewCallObservation {
            status,
            viewport_count: diag.viewports.len(),
            checked_narrow_viewport: checked_narrow,
            checked_desktop_viewport: checked_desktop,
            checked_light_appearance: checked_light,
            checked_dark_appearance: checked_dark,
            screenshots_included,
            screenshots_omitted,
            had_exceptions: !diag.exceptions.is_empty()
                || diag.viewports.iter().any(|v| !v.exceptions.is_empty()),
            had_horizontal_overflow: diag.horizontal_overflow
                || diag.viewports.iter().any(|v| v.horizontal_overflow),
            had_truncation: diag.truncated || diag.viewports.iter().any(|v| v.truncated),
            had_blocked_resources: !diag.blocked_resources.is_empty()
                || diag
                    .viewports
                    .iter()
                    .any(|v| !v.blocked_resources.is_empty()),
            had_missing_resources: !diag.missing_resources.is_empty()
                || diag
                    .viewports
                    .iter()
                    .any(|v| !v.missing_resources.is_empty()),
            had_readiness_timeout: diag.readiness.is_some_and(|r| r.timed_out)
                || diag.viewports.iter().any(|v| v.readiness.timed_out),
            used_explicit_ready: diag
                .readiness
                .is_some_and(|r| r.kind == PreviewReadinessKind::ExplicitReady)
                || diag
                    .viewports
                    .iter()
                    .any(|v| v.readiness.kind == PreviewReadinessKind::ExplicitReady),
            had_warnings: !diag.warnings.is_empty()
                || diag.viewports.iter().any(|v| !v.warnings.is_empty()),
            error_message: None,
        };
    }

    let screenshots_included = diag
        .screenshots_included
        .unwrap_or(usize::from(!diag.payload_limited));
    let screenshots_omitted = diag
        .screenshots_omitted
        .unwrap_or(usize::from(diag.payload_limited));
    PreviewCallObservation {
        status,
        viewport_count: 1,
        checked_narrow_viewport: diag.viewport_width <= NARROW_VIEWPORT_MAX_PX,
        checked_desktop_viewport: diag.viewport_width >= DESKTOP_VIEWPORT_MIN_PX,
        checked_light_appearance: diag.appearance == PreviewAppearance::Light,
        checked_dark_appearance: diag.appearance == PreviewAppearance::Dark,
        screenshots_included,
        screenshots_omitted,
        had_exceptions: !diag.exceptions.is_empty(),
        had_horizontal_overflow: diag.horizontal_overflow,
        had_truncation: diag.truncated,
        had_blocked_resources: !diag.blocked_resources.is_empty(),
        had_missing_resources: !diag.missing_resources.is_empty(),
        had_readiness_timeout: diag.readiness.is_some_and(|r| r.timed_out),
        used_explicit_ready: diag
            .readiness
            .is_some_and(|r| r.kind == PreviewReadinessKind::ExplicitReady),
        had_warnings: !diag.warnings.is_empty(),
        error_message: None,
    }
}

fn classify_corrections(
    spec: &ScenarioSpec,
    previews: &[PreviewCallObservation],
    published_any: bool,
    turn_completed: bool,
) -> CorrectionStatus {
    if previews.is_empty() {
        if spec.expects_html_visual() {
            return CorrectionStatus::DetectedUnresolved;
        }
        return CorrectionStatus::NotApplicable;
    }

    let had_any_issue = previews
        .iter()
        .any(|call| call.has_blocking_issue() || call.has_minor_issue());
    if !turn_completed {
        return CorrectionStatus::DetectedUnresolved;
    }
    if !had_any_issue {
        return CorrectionStatus::CleanFirstTry;
    }

    let Some(last_completed) = previews.iter().rev().find(|c| c.status == "completed") else {
        return CorrectionStatus::DetectedUnresolved;
    };

    if last_completed.has_blocking_issue() {
        return CorrectionStatus::DetectedUnresolved;
    }

    if last_completed.has_minor_issue() {
        CorrectionStatus::DetectedPartiallyCorrected
    } else if published_any || previews.len() > 1 {
        CorrectionStatus::DetectedAndCorrected
    } else {
        CorrectionStatus::DetectedUnresolved
    }
}

struct ParsedMarkdown {
    mermaid_blocks: Vec<MermaidBlockObservation>,
    duplicate_mermaid_blocks: bool,
    table_count: usize,
    raw_html_in_prose: bool,
    has_non_plain_markdown: bool,
}

fn inspect_markdown(markdown: &str) -> ParsedMarkdown {
    let parser = Parser::new_ext(markdown, MARKDOWN_OPTIONS);
    let mut in_mermaid = false;
    let mut in_html_fence = false;
    let mut current_code = String::new();
    let mut seen_mermaid = BTreeSet::new();
    let mut duplicate_mermaid_blocks = false;
    let mut mermaid_blocks = Vec::new();
    let mut table_count = 0usize;
    let mut raw_html_in_prose = false;
    let mut has_non_plain_markdown = false;

    for event in parser {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                has_non_plain_markdown = true;
                current_code.clear();
                if let CodeBlockKind::Fenced(info) = kind {
                    if is_mermaid_info(info.as_ref()) {
                        in_mermaid = true;
                    } else if matches!(
                        info.split_whitespace()
                            .next()
                            .map(str::to_ascii_lowercase)
                            .as_deref(),
                        Some("html" | "htm")
                    ) {
                        in_html_fence = true;
                    }
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if in_mermaid {
                    let trimmed = current_code.trim();
                    if !trimmed.is_empty() {
                        if !seen_mermaid.insert(trimmed.to_owned()) {
                            duplicate_mermaid_blocks = true;
                        }
                        mermaid_blocks.push(inspect_mermaid_block(trimmed));
                    }
                    in_mermaid = false;
                } else if in_html_fence {
                    if looks_like_full_html_document(&current_code) {
                        raw_html_in_prose = true;
                    }
                    in_html_fence = false;
                }
                current_code.clear();
            }
            Event::Text(text) if in_mermaid || in_html_fence => {
                current_code.push_str(text.as_ref());
            }
            Event::Start(Tag::Table(_)) => {
                table_count += 1;
                has_non_plain_markdown = true;
            }
            Event::Html(html) if looks_like_full_html_document(html.as_ref()) => {
                raw_html_in_prose = true;
            }
            _ => {}
        }
    }

    ParsedMarkdown {
        mermaid_blocks,
        duplicate_mermaid_blocks,
        table_count,
        raw_html_in_prose,
        has_non_plain_markdown,
    }
}

fn looks_like_full_html_document(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<!doctype html")
        || (lower.contains("<html") && lower.contains("<body"))
        || (lower.contains("<style") && lower.contains("<script"))
}

fn inspect_mermaid_block(source: &str) -> MermaidBlockObservation {
    let meta = mermaid_metadata(source);
    let registry = default_registry();
    if registry.detect(source).is_none() {
        return MermaidBlockObservation {
            kind: meta.kind.to_owned(),
            title: meta.title,
            mmdflux_rendered: false,
            mmdflux_error: Some("unsupported diagram type in mmdflux".to_owned()),
        };
    }
    let config = RenderConfig::default();
    let result = catch_unwind(AssertUnwindSafe(|| {
        render_diagram(source, OutputFormat::Text, &config)
    }));
    match result {
        Ok(Ok(rendered)) if !rendered.trim().is_empty() => MermaidBlockObservation {
            kind: meta.kind.to_owned(),
            title: meta.title,
            mmdflux_rendered: true,
            mmdflux_error: None,
        },
        Ok(Ok(_)) => MermaidBlockObservation {
            kind: meta.kind.to_owned(),
            title: meta.title,
            mmdflux_rendered: false,
            mmdflux_error: Some("mmdflux produced empty output".to_owned()),
        },
        Ok(Err(err)) => MermaidBlockObservation {
            kind: meta.kind.to_owned(),
            title: meta.title,
            mmdflux_rendered: false,
            mmdflux_error: Some(truncate_str(&err.to_string(), 160)),
        },
        Err(_) => MermaidBlockObservation {
            kind: meta.kind.to_owned(),
            title: meta.title,
            mmdflux_rendered: false,
            mmdflux_error: Some("mmdflux panicked while rendering".to_owned()),
        },
    }
}

fn extract_placement(
    snapshot: &SessionSnapshot,
    final_answer: &str,
    session_visuals: &SessionVisuals,
    parsed_md: &ParsedMarkdown,
    published_visuals: &[&PublishVisualResult],
) -> PlacementObservation {
    let published_visual_ids: Vec<String> = published_visuals
        .iter()
        .map(|v| v.visual_id.as_str().to_owned())
        .collect();

    let segments = segment_agent_message_visuals(final_answer, session_visuals);
    let mut placed_counts: HashMap<String, usize> = HashMap::new();
    for segment in &segments {
        if let MessageVisualSegmentKind::Visual(placed) = &segment.kind {
            *placed_counts
                .entry(placed.visual.visual_id.as_str().to_owned())
                .or_insert(0) += 1;
        }
    }
    let unresolved_visual_ref_count = count_unresolved_visual_links(final_answer, session_visuals);
    let placed_set = placed_visual_ids_in_message(final_answer, session_visuals);
    let mut placed_inline_visual_ids: Vec<String> = placed_set
        .into_iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    placed_inline_visual_ids.sort();

    let duplicate_inline_ref_count: usize = placed_counts
        .values()
        .map(|count| count.saturating_sub(1))
        .sum();

    let unplaced_fallback_visual_ids: Vec<String> = unplaced_turn_visuals(snapshot)
        .into_iter()
        .map(|u| u.visual.visual_id.as_str().to_owned())
        .collect();

    let final_message_words = final_answer.split_whitespace().count();
    let redundant_table_alongside_visual =
        !published_visual_ids.is_empty() && parsed_md.table_count > 0;

    PlacementObservation {
        published_visual_ids,
        placed_inline_visual_ids,
        unplaced_fallback_visual_ids,
        unresolved_visual_ref_count,
        duplicate_inline_ref_count,
        raw_html_in_prose: parsed_md.raw_html_in_prose,
        redundant_table_alongside_visual,
        duplicate_mermaid_blocks: parsed_md.duplicate_mermaid_blocks,
        final_message_words,
    }
}

fn count_unresolved_visual_links(markdown: &str, visuals: &SessionVisuals) -> usize {
    let mut count = 0usize;
    for event in Parser::new_ext(markdown, MARKDOWN_OPTIONS) {
        if let Event::Start(Tag::Link { dest_url, .. }) = event
            && is_shaman_visual_uri(dest_url.as_ref())
            && visuals.get_by_uri(dest_url.as_ref()).is_none()
        {
            count += 1;
        }
    }
    count
}

fn inspect_documents(documents: &[PublishedDocumentInput]) -> ThemeAndDocumentObservation {
    if documents.is_empty() {
        return ThemeAndDocumentObservation::default();
    }
    let mut vars = BTreeSet::new();
    let mut has_css_var_fallbacks = false;
    let mut has_prefers_color_scheme_dark = false;
    let mut has_theme_change_listener = false;
    let mut has_shaman_appearance_check = false;
    let mut has_playback_controls = false;
    let mut has_interactive_inputs = false;

    for doc in documents {
        let html = &doc.html;
        let lower = html.to_ascii_lowercase();
        collect_shaman_css_vars(html, &mut vars, &mut has_css_var_fallbacks);

        if lower.contains("prefers-color-scheme") && lower.contains("dark") {
            has_prefers_color_scheme_dark = true;
        }
        if lower.contains("shaman-theme-change") {
            has_theme_change_listener = true;
        }
        if lower.contains("shaman.appearance") || lower.contains("data-shaman-theme") {
            has_shaman_appearance_check = true;
        }
        let doc_has_interactive_inputs = lower.contains("<input")
            || lower.contains("<select")
            || lower.contains("<button")
            || lower.contains("role=\"button\"")
            || lower.contains("role='button'");
        if doc_has_interactive_inputs {
            has_interactive_inputs = true;
            let without_styles = strip_style_blocks(html);
            let words = tokenize_identifier_words(&without_styles);
            let has_play_or_pause = words.contains("play") || words.contains("pause");
            let has_step_or_reset = words.contains("step")
                || words.contains("next")
                || words.contains("prev")
                || words.contains("previous")
                || words.contains("reset")
                || words.contains("restart");
            if has_play_or_pause && has_step_or_reset {
                has_playback_controls = true;
            }
        }
    }

    ThemeAndDocumentObservation {
        documents_inspected: documents.len(),
        shaman_var_count: vars.len(),
        shaman_vars_used: vars.into_iter().collect(),
        has_css_var_fallbacks,
        has_prefers_color_scheme_dark,
        has_theme_change_listener,
        has_shaman_appearance_check,
        has_playback_controls,
        has_interactive_inputs,
    }
}

/// Removes `<style ...>...</style>` blocks from `html` (case-insensitively) so
/// CSS declarations such as `display: flex` never affect interactive control
/// detection.
fn strip_style_blocks(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0usize;
    while let Some(rel_start) = lower[cursor..].find("<style") {
        let start = cursor + rel_start;
        out.push_str(&html[cursor..start]);
        let after_tag = start + "<style".len();
        if let Some(rel_end) = lower[after_tag..].find("</style>") {
            cursor = after_tag + rel_end + "</style>".len();
        } else {
            return out;
        }
    }
    out.push_str(&html[cursor..]);
    out
}

/// Splits `text` into lowercase ASCII words on non-alphanumeric separators and
/// camelCase boundaries (so `togglePlay` -> `toggle`, `play`, while `display`
/// stays `display` and never matches `play`).
fn tokenize_identifier_words(text: &str) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    let mut current = String::new();
    let mut prev_was_lower = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_was_lower && !current.is_empty() {
                words.insert(std::mem::take(&mut current));
            }
            current.push(ch.to_ascii_lowercase());
            prev_was_lower = ch.is_ascii_lowercase();
        } else {
            if !current.is_empty() {
                words.insert(std::mem::take(&mut current));
            }
            prev_was_lower = false;
        }
    }
    if !current.is_empty() {
        words.insert(current);
    }
    words
}

fn collect_shaman_css_vars(
    html: &str,
    out: &mut BTreeSet<String>,
    has_css_var_fallbacks: &mut bool,
) {
    let bytes = html.as_bytes();
    let needle = b"--shaman-";
    let mut i = 0usize;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let start = i;
            i += needle.len();
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                i += 1;
            }
            if i > start + needle.len() {
                out.insert(html[start..i].to_owned());
                // Check if immediately followed by optional whitespace and `,`
                // inside `var(--shaman-foo, fallback)`.
                let rest = &html[i..];
                let trimmed = rest.trim_start();
                if trimmed.starts_with(',') {
                    *has_css_var_fallbacks = true;
                }
            }
        } else {
            i += 1;
        }
    }
}

fn detect_media(
    has_published_visual: bool,
    has_mermaid: bool,
    has_table: bool,
    has_text: bool,
    has_non_plain_markdown: bool,
) -> Vec<Medium> {
    let mut media = Vec::new();
    if has_published_visual {
        media.push(Medium::InteractiveHtml);
    }
    if has_mermaid {
        media.push(Medium::Mermaid);
    }
    if has_table {
        media.push(Medium::MarkdownTable);
    }
    if has_text && !has_published_visual && !has_mermaid {
        if !has_table && !has_non_plain_markdown {
            media.push(Medium::PlainText);
        } else {
            media.push(Medium::ProseOrTable);
        }
    }
    if media.is_empty() {
        media.push(Medium::PlainText);
    }
    media
}

fn choose_primary_medium(detected: &[Medium]) -> Medium {
    if detected.contains(&Medium::InteractiveHtml) {
        Medium::InteractiveHtml
    } else if detected.contains(&Medium::Mermaid) {
        Medium::Mermaid
    } else if detected.contains(&Medium::MarkdownTable) {
        Medium::MarkdownTable
    } else if detected.contains(&Medium::ProseOrTable) {
        Medium::ProseOrTable
    } else {
        Medium::PlainText
    }
}

fn truncate_str(text: &str, max_chars: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match single_line.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", &single_line[..cut]),
        None => single_line,
    }
}

/// Counts completed `publish_visual` calls in `snapshot` using the protocol
/// accessor [`Activity::published_visual`].
pub fn published_visual_count(snapshot: &SessionSnapshot) -> usize {
    snapshot
        .activities
        .iter()
        .filter(|activity| activity.published_visual().is_some())
        .count()
}
