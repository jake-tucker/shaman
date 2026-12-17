//! Serializable report format, Markdown summary rendering, and cross-run
//! comparison for manual visual authoring evaluations (#1237, parent #1211).

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs, io,
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::{
    rubric::{DimensionScore, HumanReview, RubricScores, RunObservations},
    scenarios::{Medium, ScenarioId},
};

/// Schema version stamped into saved evaluation reports so tooling can detect
/// incompatible formats cleanly.
pub const REPORT_SCHEMA_VERSION: u32 = 1;

/// Complete evaluation report for one manual run across one or more
/// `(provider, model, scenario)` triples.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct EvalReport {
    pub schema_version: u32,
    pub generated_at: String,
    pub shaman_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_revision: Option<String>,
    pub host_os: String,
    pub host_arch: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_cli_versions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_providers: Vec<SkippedProvider>,
    pub runs: Vec<ScenarioRunRecord>,
}

/// A provider omitted from an evaluation run because it was unavailable or not
/// signed in.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct SkippedProvider {
    pub provider: String,
    pub reason: String,
}

/// Artifact paths saved for one published visual during a live run.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PublishedVisualArtifact {
    pub visual_id: String,
    pub title: String,
    pub description: String,
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_path: Option<String>,
}

/// Complete record for one `(provider, model, scenario)` evaluation run.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ScenarioRunRecord {
    pub provider: String,
    pub requested_model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actual_models: Vec<String>,
    pub scenario_id: ScenarioId,
    pub scenario_title: String,
    pub prompt: String,
    pub elapsed_ms: u64,
    pub observations: RunObservations,
    pub scores: RubricScores,
    pub score_earned: u32,
    pub score_possible: u32,
    pub score_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub final_answer_excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub published_visuals: Vec<PublishedVisualArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_review: Option<HumanReview>,
}

impl ScenarioRunRecord {
    /// Display label combining provider and actual model (falling back to
    /// requested model when the provider reported no actual model evidence).
    pub fn provider_model_label(&self) -> String {
        let model = actual_model_name(self);
        format!("{}/{model}", self.provider)
    }

    /// Recomputes `score_earned`, `score_possible`, and `score_percent` from
    /// [`Self::scores`].
    pub fn recompute_totals(&mut self) {
        let (earned, possible) = self.scores.totals();
        self.score_earned = earned;
        self.score_possible = possible;
        self.score_percent = self.scores.percentage();
    }
}

impl EvalReport {
    /// Writes pretty JSON to `path`, creating parent directories as needed.
    pub fn write_json(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|err| io::Error::other(format!("serialize evaluation report: {err}")))?;
        fs::write(path, format!("{json}\n"))
    }

    /// Reads an [`EvalReport`] from JSON at `path`.
    pub fn read_json(path: &Path) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw)
            .map_err(|err| io::Error::other(format!("parse evaluation report: {err}")))
    }

    /// Renders a human-readable Markdown report including a cross-provider
    /// comparison matrix and detailed per-run outcomes.
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Visual authoring manual evaluation report");
        let _ = writeln!(out);
        let _ = writeln!(out, "- **Generated at:** {}", self.generated_at);
        let _ = writeln!(out, "- **Shaman version:** {}", self.shaman_version);
        if let Some(rev) = &self.git_revision {
            let _ = writeln!(out, "- **Git revision:** `{rev}`");
        }
        let _ = writeln!(out, "- **Host:** {}/{}", self.host_os, self.host_arch);
        if !self.provider_cli_versions.is_empty() {
            let versions: Vec<String> = self
                .provider_cli_versions
                .iter()
                .map(|(provider, ver)| format!("{provider} (`{ver}`)"))
                .collect();
            let _ = writeln!(out, "- **Provider CLIs:** {}", versions.join(", "));
        }
        if !self.skipped_providers.is_empty() {
            let skipped: Vec<String> = self
                .skipped_providers
                .iter()
                .map(|s| format!("{} ({})", s.provider, s.reason))
                .collect();
            let _ = writeln!(out, "- **Skipped providers:** {}", skipped.join("; "));
        }
        let _ = writeln!(out);

        // Cross-provider / model matrix
        let mut columns: Vec<String> = Vec::new();
        for run in &self.runs {
            let col = run.provider_model_label();
            if !columns.contains(&col) {
                columns.push(col);
            }
        }
        if !columns.is_empty() {
            let _ = writeln!(out, "## Cross-provider matrix");
            let _ = writeln!(out);
            let _ = write!(out, "| Scenario |");
            for col in &columns {
                let _ = write!(out, " {col} |");
            }
            let _ = writeln!(out);
            let _ = write!(out, "| --- |");
            for _ in &columns {
                let _ = write!(out, " --- |");
            }
            let _ = writeln!(out);

            let scenario_ids: BTreeSet<ScenarioId> =
                self.runs.iter().map(|r| r.scenario_id).collect();
            for scenario_id in scenario_ids {
                let title = self
                    .runs
                    .iter()
                    .find(|r| r.scenario_id == scenario_id)
                    .map_or(scenario_id.as_str(), |r| r.scenario_title.as_str());
                let _ = write!(out, "| {title} |");
                for col in &columns {
                    if let Some(run) = self
                        .runs
                        .iter()
                        .find(|r| r.scenario_id == scenario_id && r.provider_model_label() == *col)
                    {
                        if run.error.is_some() {
                            let _ = write!(
                                out,
                                " ERROR · {}/{} ({:.0}%) |",
                                run.score_earned, run.score_possible, run.score_percent
                            );
                        } else {
                            let _ = write!(
                                out,
                                " {}/{} ({:.0}%) · {} |",
                                run.score_earned,
                                run.score_possible,
                                run.score_percent,
                                run.observations.primary_medium.label()
                            );
                        }
                    } else {
                        let _ = write!(out, " — |");
                    }
                }
                let _ = writeln!(out);
            }
            let _ = writeln!(out);
        }

        // Per-run summary table
        let _ = writeln!(out, "## Run outcomes");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Provider | Model | Scenario | Medium | Diagnostics | Correction | Theme | Placement | Total | Elapsed |"
        );
        let _ = writeln!(
            out,
            "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |"
        );
        for run in &self.runs {
            let model = actual_model_name(run);
            let total_cell = if run.error.is_some() {
                format!(
                    "{}/{} ({:.0}%) · ERROR",
                    run.score_earned, run.score_possible, run.score_percent
                )
            } else {
                format!(
                    "{}/{} ({:.0}%)",
                    run.score_earned, run.score_possible, run.score_percent
                )
            };
            let _ = writeln!(
                out,
                "| {} | `{}` | {} | {} ({}) | {} | {} | {} | {} | {} | {:.1}s |",
                run.provider,
                model,
                run.scenario_id.as_str(),
                run.observations.primary_medium.label(),
                run.scores.medium_choice.score.short_label(),
                run.scores.diagnostics_and_screenshots.score.short_label(),
                run.scores.problem_correction.score.short_label(),
                run.scores.theme_usage.score.short_label(),
                run.scores.placement_and_repetition.score.short_label(),
                total_cell,
                run.elapsed_ms as f64 / 1000.0,
            );
        }
        let _ = writeln!(out);

        // Detailed rationales per run
        let _ = writeln!(out, "## Per-run notes");
        let _ = writeln!(out);
        for run in &self.runs {
            let _ = writeln!(
                out,
                "### {} · {} ({})",
                run.provider_model_label(),
                run.scenario_title,
                run.scenario_id.as_str()
            );
            let _ = writeln!(out);
            let _ = writeln!(out, "- **Prompt:** {}", run.prompt);
            if !run.actual_models.is_empty() {
                let _ = writeln!(
                    out,
                    "- **Requested / actual model:** `{}` / `{}`",
                    run.requested_model,
                    run.actual_models.join(", ")
                );
            } else {
                let _ = writeln!(out, "- **Requested model:** `{}`", run.requested_model);
            }
            let _ = writeln!(
                out,
                "- **Observed outcome:** turn `{}` · primary medium `{}` · {} preview(s) · {} published visual(s) · {} Mermaid block(s)",
                run.observations.turn_status,
                run.observations.primary_medium.label(),
                run.observations.preview_calls.len(),
                run.observations.placement.published_visual_ids.len(),
                run.observations.mermaid_blocks.len(),
            );
            if !run.observations.guide_topics_read.is_empty() {
                let _ = writeln!(
                    out,
                    "- **Guide topics read:** {}",
                    run.observations.guide_topics_read.join(", ")
                );
            }
            if let Some(passed) = run.observations.cargo_test_passed {
                let _ = writeln!(out, "- **Workspace `cargo test` passed:** {passed}");
            }
            if let Some(err) = &run.error {
                let _ = writeln!(out, "- **Run error:** {err}");
            }
            let _ = writeln!(
                out,
                "- **Medium choice ({}):** {}",
                run.scores.medium_choice.score.label(),
                run.scores.medium_choice.rationale
            );
            let _ = writeln!(
                out,
                "- **Diagnostics & screenshots ({}):** {}",
                run.scores.diagnostics_and_screenshots.score.label(),
                run.scores.diagnostics_and_screenshots.rationale
            );
            let _ = writeln!(
                out,
                "- **Problem correction ({}):** {}",
                run.scores.problem_correction.score.label(),
                run.scores.problem_correction.rationale
            );
            let _ = writeln!(
                out,
                "- **Theme usage ({}):** {}",
                run.scores.theme_usage.score.label(),
                run.scores.theme_usage.rationale
            );
            let _ = writeln!(
                out,
                "- **Placement & repetition ({}):** {}",
                run.scores.placement_and_repetition.score.label(),
                run.scores.placement_and_repetition.rationale
            );
            if !run.published_visuals.is_empty() {
                let _ = writeln!(out, "- **Published visuals:**");
                for vis in &run.published_visuals {
                    let _ = writeln!(
                        out,
                        "  - `{}` — {} ({}×{} px; doc: {}, still: {}, export: {})",
                        vis.visual_id,
                        vis.title,
                        vis.viewport_width,
                        vis.captured_height,
                        vis.document_path.as_deref().unwrap_or("none"),
                        vis.still_path.as_deref().unwrap_or("none"),
                        vis.export_path.as_deref().unwrap_or("none"),
                    );
                }
            }
            if let Some(review) = &run.human_review {
                let who = review.reviewer.as_deref().unwrap_or("reviewer");
                let _ = writeln!(
                    out,
                    "- **Human review ({who}):** visual polish = {}, notes: {}",
                    review
                        .visual_polish
                        .map_or("unscored", DimensionScore::label),
                    if review.notes.is_empty() {
                        "(none)"
                    } else {
                        review.notes.as_str()
                    }
                );
            }
            let _ = writeln!(out);
        }

        out
    }
}

/// Direction of score change between a baseline run and a candidate run.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonTrend {
    Improved,
    Regressed,
    Unchanged,
    Added,
    Removed,
    Errored,
}

impl ComparisonTrend {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Improved => "improved",
            Self::Regressed => "regressed",
            Self::Unchanged => "unchanged",
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Errored => "errored",
        }
    }
}

/// Comparison entry for one `(provider, scenario_id)` pair across two reports.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ScenarioComparisonEntry {
    pub provider: String,
    pub scenario_id: ScenarioId,
    pub trend: ComparisonTrend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_medium: Option<Medium>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_medium: Option<Medium>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimension_changes: Vec<String>,
}

/// Structured diff between a baseline [`EvalReport`] and a candidate
/// [`EvalReport`].
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ReportComparison {
    pub baseline_revision: String,
    pub candidate_revision: String,
    pub improved: usize,
    pub regressed: usize,
    pub unchanged: usize,
    pub added: usize,
    pub removed: usize,
    #[serde(default)]
    pub errored: usize,
    pub entries: Vec<ScenarioComparisonEntry>,
}

/// Compares `baseline` against `candidate`, matching runs by
/// `(provider, scenario_id)` so maintainers can track changes across Shaman
/// revisions or model upgrades for each provider.
pub fn compare_reports(baseline: &EvalReport, candidate: &EvalReport) -> ReportComparison {
    let mut base_map: BTreeMap<(String, ScenarioId), &ScenarioRunRecord> = BTreeMap::new();
    for run in &baseline.runs {
        base_map.insert((run.provider.clone(), run.scenario_id), run);
    }
    let mut cand_map: BTreeMap<(String, ScenarioId), &ScenarioRunRecord> = BTreeMap::new();
    for run in &candidate.runs {
        cand_map.insert((run.provider.clone(), run.scenario_id), run);
    }

    let keys: BTreeSet<(String, ScenarioId)> =
        base_map.keys().chain(cand_map.keys()).cloned().collect();

    let mut improved = 0usize;
    let mut regressed = 0usize;
    let mut unchanged = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut errored = 0usize;
    let mut entries = Vec::with_capacity(keys.len());

    for (provider, scenario_id) in keys {
        match (
            base_map.get(&(provider.clone(), scenario_id)),
            cand_map.get(&(provider.clone(), scenario_id)),
        ) {
            (Some(base), Some(cand)) => {
                let delta = cand.score_percent - base.score_percent;
                let mut dimension_changes = diff_dimensions(&base.scores, &cand.scores);
                let trend = if let Some(err) = &cand.error {
                    errored += 1;
                    dimension_changes.push(format!("candidate error: {err}"));
                    ComparisonTrend::Errored
                } else if base.error.is_some() {
                    improved += 1;
                    dimension_changes.push("recovered from baseline error".to_owned());
                    ComparisonTrend::Improved
                } else if delta > 0.05 {
                    improved += 1;
                    ComparisonTrend::Improved
                } else if delta < -0.05 {
                    regressed += 1;
                    ComparisonTrend::Regressed
                } else {
                    unchanged += 1;
                    ComparisonTrend::Unchanged
                };
                entries.push(ScenarioComparisonEntry {
                    provider,
                    scenario_id,
                    trend,
                    baseline_model: Some(actual_model_name(base)),
                    candidate_model: Some(actual_model_name(cand)),
                    baseline_medium: Some(base.observations.primary_medium),
                    candidate_medium: Some(cand.observations.primary_medium),
                    baseline_percent: Some(base.score_percent),
                    candidate_percent: Some(cand.score_percent),
                    delta_percent: Some(delta),
                    baseline_error: base.error.clone(),
                    candidate_error: cand.error.clone(),
                    dimension_changes,
                });
            }
            (None, Some(cand)) => {
                let mut dimension_changes = Vec::new();
                let trend = if let Some(err) = &cand.error {
                    errored += 1;
                    dimension_changes.push(format!("candidate error: {err}"));
                    ComparisonTrend::Errored
                } else {
                    added += 1;
                    ComparisonTrend::Added
                };
                entries.push(ScenarioComparisonEntry {
                    provider,
                    scenario_id,
                    trend,
                    baseline_model: None,
                    candidate_model: Some(actual_model_name(cand)),
                    baseline_medium: None,
                    candidate_medium: Some(cand.observations.primary_medium),
                    baseline_percent: None,
                    candidate_percent: Some(cand.score_percent),
                    delta_percent: None,
                    baseline_error: None,
                    candidate_error: cand.error.clone(),
                    dimension_changes,
                });
            }
            (Some(base), None) => {
                removed += 1;
                entries.push(ScenarioComparisonEntry {
                    provider,
                    scenario_id,
                    trend: ComparisonTrend::Removed,
                    baseline_model: Some(actual_model_name(base)),
                    candidate_model: None,
                    baseline_medium: Some(base.observations.primary_medium),
                    candidate_medium: None,
                    baseline_percent: Some(base.score_percent),
                    candidate_percent: None,
                    delta_percent: None,
                    baseline_error: base.error.clone(),
                    candidate_error: None,
                    dimension_changes: Vec::new(),
                });
            }
            (None, None) => unreachable!("key came from union of maps"),
        }
    }

    ReportComparison {
        baseline_revision: report_revision_label(baseline),
        candidate_revision: report_revision_label(candidate),
        improved,
        regressed,
        unchanged,
        added,
        removed,
        errored,
        entries,
    }
}

impl ReportComparison {
    /// Renders a Markdown summary table comparing the baseline and candidate
    /// reports.
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "# Visual authoring evaluation comparison");
        let _ = writeln!(out);
        let _ = writeln!(out, "- **Baseline:** {}", self.baseline_revision);
        let _ = writeln!(out, "- **Candidate:** {}", self.candidate_revision);
        let _ = writeln!(
            out,
            "- **Summary:** {} improved, {} regressed, {} unchanged, {} added, {} removed, {} errored",
            self.improved, self.regressed, self.unchanged, self.added, self.removed, self.errored
        );
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "| Provider | Scenario | Trend | Model | Medium | Score | Dimension changes |"
        );
        let _ = writeln!(out, "| --- | --- | --- | --- | --- | --- | --- |");
        for entry in &self.entries {
            let model_col = match (&entry.baseline_model, &entry.candidate_model) {
                (Some(a), Some(b)) if a == b => format!("`{a}`"),
                (Some(a), Some(b)) => format!("`{a}` -> `{b}`"),
                (None, Some(b)) => format!("`{b}`"),
                (Some(a), None) => format!("`{a}`"),
                (None, None) => "—".to_owned(),
            };
            let medium_col = match (entry.baseline_medium, entry.candidate_medium) {
                (Some(a), Some(b)) if a == b => a.label().to_owned(),
                (Some(a), Some(b)) => format!("{} -> {}", a.label(), b.label()),
                (None, Some(b)) => b.label().to_owned(),
                (Some(a), None) => a.label().to_owned(),
                (None, None) => "—".to_owned(),
            };
            let score_col = if entry.candidate_error.is_some() {
                match entry.baseline_percent {
                    Some(a) => format!("{a:.0}% -> ERROR"),
                    None => "ERROR".to_owned(),
                }
            } else if entry.baseline_error.is_some() {
                match entry.candidate_percent {
                    Some(b) => format!("ERROR -> {b:.0}%"),
                    None => "ERROR".to_owned(),
                }
            } else {
                match (
                    entry.baseline_percent,
                    entry.candidate_percent,
                    entry.delta_percent,
                ) {
                    (Some(a), Some(b), Some(d)) => format!("{a:.0}% -> {b:.0}% ({d:+.0}%)"),
                    (None, Some(b), _) => format!("{b:.0}%"),
                    (Some(a), None, _) => format!("{a:.0}%"),
                    _ => "—".to_owned(),
                }
            };
            let dims = if entry.dimension_changes.is_empty() {
                "—".to_owned()
            } else {
                entry.dimension_changes.join("; ")
            };
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} |",
                entry.provider,
                entry.scenario_id.as_str(),
                entry.trend.label(),
                model_col,
                medium_col,
                score_col,
                dims
            );
        }
        out
    }
}

fn actual_model_name(run: &ScenarioRunRecord) -> String {
    run.actual_models
        .first()
        .filter(|m| !m.is_empty())
        .cloned()
        .unwrap_or_else(|| run.requested_model.clone())
}

fn report_revision_label(report: &EvalReport) -> String {
    match &report.git_revision {
        Some(rev) if !rev.is_empty() => format!("{} ({rev})", report.shaman_version),
        _ => format!("{} ({})", report.shaman_version, report.generated_at),
    }
}

fn diff_dimensions(base: &RubricScores, cand: &RubricScores) -> Vec<String> {
    let pairs = [
        ("medium", base.medium_choice.score, cand.medium_choice.score),
        (
            "diagnostics",
            base.diagnostics_and_screenshots.score,
            cand.diagnostics_and_screenshots.score,
        ),
        (
            "correction",
            base.problem_correction.score,
            cand.problem_correction.score,
        ),
        ("theme", base.theme_usage.score, cand.theme_usage.score),
        (
            "placement",
            base.placement_and_repetition.score,
            cand.placement_and_repetition.score,
        ),
    ];
    pairs
        .into_iter()
        .filter(|(_, a, b)| a != b)
        .map(|(name, a, b)| format!("{name}: {} -> {}", a.short_label(), b.short_label()))
        .collect()
}
