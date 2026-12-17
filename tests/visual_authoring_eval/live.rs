//! Explicitly invoked manual live evaluation runner across installed providers
//! (#1237, parent #1211).
//!
//! Follows the double-gated live Broker smoke precedent (`tests/broker_smoke.rs`
//! and `tests/visual_preview_smoke.rs`): every live test carries `#[ignore]` AND
//! checks `SHAMAN_VISUAL_EVAL=1` at runtime so live model calls never run during
//! ordinary `cargo nextest run` or CI.
//!
//! Run on Windows, macOS, or Linux:
//!
//! ```text
//! SHAMAN_VISUAL_EVAL=1 cargo nextest run --test integration --run-ignored ignored-only --no-capture visual_authoring_eval::live::run_manual_visual_authoring_evaluation
//! ```
//!
//! Optional environment variables:
//! - `SHAMAN_VISUAL_EVAL_PROVIDERS`: comma-separated subset of `claude,codex,copilot`
//! - `SHAMAN_VISUAL_EVAL_MODELS`: comma-separated `provider=model` overrides
//! - `SHAMAN_VISUAL_EVAL_SCENARIOS`: comma-separated scenario IDs or aliases
//! - `SHAMAN_VISUAL_EVAL_OUT`: directory for `report.json`, `report.md`, and saved visuals
//! - `SHAMAN_VISUAL_EVAL_BASELINE`: path to an earlier `report.json` to diff against
//! - `SHAMAN_VISUAL_EVAL_STEP_SECS`: per-scenario deadline in seconds (default 300)
//! - `SHAMAN_PREVIEW_BROWSER_DATA_DIR`: reuse an already-installed preview browser dir
//! - `SHAMAN_CLAUDE_PATH`, `SHAMAN_CODEX_PATH`, `SHAMAN_COPILOT_PATH`, `SHAMAN_LOG`

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use jiff::Timestamp;
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    preview_browser::PreviewBrowserManager,
    protocol::{
        Activity, AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt,
        MessageRole, MessageStatus, ModelAvailability, ModelCatalog, ModelDescriptor, ModelId,
        PromptId, ProviderCatalogStatus, ProviderId, ProviderUnavailability, SessionSnapshot,
    },
    provider::{ClaudeRuntime, CodexRuntime, CopilotRuntime, ProviderRuntime},
    server::{ServerConfig, ServerTimings, SharedPreviewBrowserManager},
};
use shaman_client_model::visuals::SessionVisuals;
use tokio::time::timeout;

use crate::support::{enabled_server, receive_initial_state};

use super::{
    report::{
        EvalReport, PublishedVisualArtifact, REPORT_SCHEMA_VERSION, ScenarioRunRecord,
        SkippedProvider, compare_reports,
    },
    rubric::{PublishedDocumentInput, WorkspaceOutcome, evaluate_session},
    scenarios::{ScenarioId, ScenarioSpec, scenario_spec},
};

/// Explicit opt-in environment variable guarding all live model calls.
pub const LIVE_GATE_ENV: &str = "SHAMAN_VISUAL_EVAL";

/// Default per-scenario deadline for real provider turns.
const DEFAULT_STEP_TIMEOUT_SECS: u64 = 300;

/// Built-in providers evaluated when `SHAMAN_VISUAL_EVAL_PROVIDERS` is unset.
pub const BUILTIN_PROVIDERS: [&str; 3] = ["claude", "codex", "copilot"];

/// Whether a raw environment variable value opts into live evaluation calls.
pub fn is_live_gate_enabled_value(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let trimmed = v.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
    })
}

fn live_gate_enabled() -> bool {
    let raw = std::env::var(LIVE_GATE_ENV).ok();
    is_live_gate_enabled_value(raw.as_deref())
}

/// Parsed configuration for a manual live evaluation invocation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveEvalConfig {
    pub providers: Vec<String>,
    pub model_overrides: BTreeMap<String, String>,
    pub scenarios: Vec<ScenarioId>,
    pub step_timeout: Duration,
    pub output_dir: Option<PathBuf>,
    pub baseline_report: Option<PathBuf>,
    pub preview_browser_data_dir: Option<PathBuf>,
}

/// Parses provider selection from `SHAMAN_VISUAL_EVAL_PROVIDERS`.
pub fn parse_provider_filter(raw: Option<&str>) -> Result<Vec<String>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(BUILTIN_PROVIDERS.iter().map(|s| (*s).to_owned()).collect());
    };
    let mut out = Vec::new();
    for part in raw.split(',') {
        let name = part.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        if !BUILTIN_PROVIDERS.contains(&name.as_str()) {
            return Err(format!(
                "unknown provider `{name}` in SHAMAN_VISUAL_EVAL_PROVIDERS (expected one of: {})",
                BUILTIN_PROVIDERS.join(", ")
            ));
        }
        if !out.contains(&name) {
            out.push(name);
        }
    }
    if out.is_empty() {
        return Err("SHAMAN_VISUAL_EVAL_PROVIDERS named no providers".to_owned());
    }
    Ok(out)
}

/// Parses `provider=model` overrides from `SHAMAN_VISUAL_EVAL_MODELS`.
pub fn parse_model_overrides(raw: Option<&str>) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(map);
    };
    for pair in raw.split(',') {
        let trimmed = pair.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((provider, model)) = trimmed.split_once('=') else {
            return Err(format!(
                "invalid SHAMAN_VISUAL_EVAL_MODELS entry `{trimmed}` (expected `provider=model`)"
            ));
        };
        let provider = provider.trim().to_ascii_lowercase();
        let model = model.trim();
        if !BUILTIN_PROVIDERS.contains(&provider.as_str()) {
            return Err(format!(
                "unknown provider `{provider}` in SHAMAN_VISUAL_EVAL_MODELS"
            ));
        }
        if model.is_empty() {
            return Err(format!(
                "empty model override for provider `{provider}` in SHAMAN_VISUAL_EVAL_MODELS"
            ));
        }
        map.insert(provider, model.to_owned());
    }
    Ok(map)
}

/// Parses scenario selection from `SHAMAN_VISUAL_EVAL_SCENARIOS`.
pub fn parse_scenario_filter(raw: Option<&str>) -> Result<Vec<ScenarioId>, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(ScenarioId::ALL.to_vec());
    };
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(id) = ScenarioId::parse(trimmed) else {
            let valid: Vec<&str> = ScenarioId::ALL.iter().map(|s| s.as_str()).collect();
            return Err(format!(
                "unknown scenario `{trimmed}` in SHAMAN_VISUAL_EVAL_SCENARIOS (expected one of: {})",
                valid.join(", ")
            ));
        };
        if !out.contains(&id) {
            out.push(id);
        }
    }
    if out.is_empty() {
        return Err("SHAMAN_VISUAL_EVAL_SCENARIOS named no scenarios".to_owned());
    }
    Ok(out)
}

impl LiveEvalConfig {
    fn from_env() -> Result<Self, String> {
        let providers = parse_provider_filter(
            std::env::var("SHAMAN_VISUAL_EVAL_PROVIDERS")
                .ok()
                .as_deref(),
        )?;
        let model_overrides =
            parse_model_overrides(std::env::var("SHAMAN_VISUAL_EVAL_MODELS").ok().as_deref())?;
        let scenarios = parse_scenario_filter(
            std::env::var("SHAMAN_VISUAL_EVAL_SCENARIOS")
                .ok()
                .as_deref(),
        )?;
        let step_timeout = std::env::var("SHAMAN_VISUAL_EVAL_STEP_SECS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|&secs| secs > 0)
            .map_or_else(
                || Duration::from_secs(DEFAULT_STEP_TIMEOUT_SECS),
                Duration::from_secs,
            );
        let output_dir = non_empty_env_path("SHAMAN_VISUAL_EVAL_OUT");
        let baseline_report = non_empty_env_path("SHAMAN_VISUAL_EVAL_BASELINE");
        let preview_browser_data_dir = non_empty_env_path("SHAMAN_PREVIEW_BROWSER_DATA_DIR");
        Ok(Self {
            providers,
            model_overrides,
            scenarios,
            step_timeout,
            output_dir,
            baseline_report,
            preview_browser_data_dir,
        })
    }
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "set SHAMAN_VISUAL_EVAL=1 to run live visual authoring evaluations against installed providers"]
async fn run_manual_visual_authoring_evaluation() {
    if !live_gate_enabled() {
        eprintln!("skipping visual authoring evaluation: set {LIVE_GATE_ENV}=1 to opt in");
        return;
    }
    trace_server_when_asked();
    let config = LiveEvalConfig::from_env().expect("valid visual authoring evaluation env vars");
    let out_dir = resolve_output_dir(config.output_dir.as_deref());
    fs::create_dir_all(&out_dir).expect("create evaluation output directory");
    println!(
        "Visual authoring manual evaluation output: {}",
        out_dir.display()
    );

    let mut cli_versions = BTreeMap::new();
    for provider in &config.providers {
        let (env_var, bin) = provider_cli_spec(provider);
        let version = cli_version(env_var, bin);
        println!("  {provider} --version: {version}");
        cli_versions.insert(provider.clone(), version);
    }

    let state_dir = tempfile::tempdir().expect("create isolated evaluation state dir");
    let config_dir = tempfile::tempdir().expect("create isolated evaluation config dir");
    fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{
  "provider": {
    "claude": { "enabled": true, "permissionMode": "bypassPermissions" },
    "codex": { "enabled": true, "approvalPolicy": "never", "sandboxMode": "workspace-write" },
    "copilot": { "enabled": true, "permissions": "allowAll" }
  },
  "derivation": { "errand": "off" },
  "visuals": { "previewBrowser": "automatic" }
}
"#,
    )
    .expect("write evaluation Config Document");

    let runtimes = build_runtimes(&config.providers);
    let mut timings = ServerTimings::default();
    if let Some(browser_dir) = &config.preview_browser_data_dir {
        timings.preview_browser = Some(SharedPreviewBrowserManager(PreviewBrowserManager::new(
            browser_dir,
        )));
    }

    let channel = "visual-authoring-eval";
    let server = enabled_server::spawn_with_providers_and_timings(
        ServerConfig::new(state_dir.path(), channel)
            .expect("configure evaluation server")
            .with_config_dir(config_dir.path()),
        runtimes,
        timings,
    )
    .await
    .expect("spawn evaluation server");

    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir.path(), channel).expect("configure evaluation client"),
    )
    .await
    .expect("connect evaluation client");
    receive_initial_state(&mut client).await;

    let catalog = client
        .refresh_models()
        .await
        .expect("refresh provider model catalogs");

    let mut usable_targets: Vec<(String, ModelId)> = Vec::new();
    let mut skipped_providers = Vec::new();
    for provider in &config.providers {
        match resolve_provider_model(&catalog, provider, config.model_overrides.get(provider)) {
            Ok(model_id) => {
                println!("  target: {provider}/{model_id}");
                usable_targets.push((provider.clone(), model_id));
            }
            Err(reason) => {
                eprintln!("  skipping {provider}: {reason}");
                skipped_providers.push(SkippedProvider {
                    provider: provider.clone(),
                    reason,
                });
            }
        }
    }

    let mut runs = Vec::new();
    for (provider, model_id) in &usable_targets {
        for &scenario_id in &config.scenarios {
            let spec = scenario_spec(scenario_id);
            println!(
                "running {provider}/{model_id} · {} ({})...",
                spec.title,
                spec.id.as_str()
            );
            let record = run_one_scenario(
                &mut client,
                provider,
                model_id,
                spec,
                config.step_timeout,
                &out_dir,
            )
            .await;
            println!(
                "  done: {}/{} ({:.0}%) · medium={} · previews={} · visuals={} · {:.1}s",
                record.score_earned,
                record.score_possible,
                record.score_percent,
                record.observations.primary_medium.label(),
                record.observations.preview_calls.len(),
                record.observations.placement.published_visual_ids.len(),
                record.elapsed_ms as f64 / 1000.0
            );
            runs.push(record);
        }
    }

    let report = EvalReport {
        schema_version: REPORT_SCHEMA_VERSION,
        generated_at: Timestamp::now().to_string(),
        shaman_version: env!("CARGO_PKG_VERSION").to_owned(),
        git_revision: current_git_revision(),
        host_os: std::env::consts::OS.to_owned(),
        host_arch: std::env::consts::ARCH.to_owned(),
        provider_cli_versions: cli_versions,
        skipped_providers,
        runs,
    };

    let report_json_path = out_dir.join("report.json");
    let report_md_path = out_dir.join("report.md");
    report
        .write_json(&report_json_path)
        .expect("write evaluation report.json");
    let markdown = report.render_markdown();
    fs::write(&report_md_path, &markdown).expect("write evaluation report.md");
    println!("\n{markdown}");
    println!("Saved JSON report: {}", report_json_path.display());
    println!("Saved Markdown report: {}", report_md_path.display());

    if let Some(baseline_path) = &config.baseline_report {
        let baseline = EvalReport::read_json(baseline_path)
            .unwrap_or_else(|err| panic!("read baseline {}: {err}", baseline_path.display()));
        let comparison = compare_reports(&baseline, &report);
        let cmp_json_path = out_dir.join("comparison.json");
        let cmp_md_path = out_dir.join("comparison.md");
        let cmp_json = serde_json::to_string_pretty(&comparison).expect("serialize comparison");
        let cmp_md = comparison.render_markdown();
        fs::write(&cmp_json_path, format!("{cmp_json}\n")).expect("write comparison.json");
        fs::write(&cmp_md_path, &cmp_md).expect("write comparison.md");
        println!("\n{cmp_md}");
        println!("Saved comparison: {}", cmp_md_path.display());
    }

    drop(client);
    timeout(Duration::from_secs(60), server.shutdown())
        .await
        .expect("evaluation server shutdown stays bounded")
        .expect("shut down evaluation server");
}

/// Offline helper that compares two previously saved `report.json` files and
/// prints a Markdown diff table (and writes `comparison.md` when
/// `SHAMAN_VISUAL_EVAL_OUT` is set). Spends zero model calls.
#[test]
#[ignore = "set SHAMAN_VISUAL_EVAL_BASELINE and SHAMAN_VISUAL_EVAL_CANDIDATE to compare saved evaluation reports"]
fn compare_saved_visual_authoring_reports() {
    let Some(baseline_path) = non_empty_env_path("SHAMAN_VISUAL_EVAL_BASELINE") else {
        eprintln!(
            "skipping report comparison: set SHAMAN_VISUAL_EVAL_BASELINE and SHAMAN_VISUAL_EVAL_CANDIDATE"
        );
        return;
    };
    let Some(candidate_path) = non_empty_env_path("SHAMAN_VISUAL_EVAL_CANDIDATE") else {
        eprintln!(
            "skipping report comparison: set SHAMAN_VISUAL_EVAL_BASELINE and SHAMAN_VISUAL_EVAL_CANDIDATE"
        );
        return;
    };
    let baseline = EvalReport::read_json(&baseline_path)
        .unwrap_or_else(|err| panic!("read baseline {}: {err}", baseline_path.display()));
    let candidate = EvalReport::read_json(&candidate_path)
        .unwrap_or_else(|err| panic!("read candidate {}: {err}", candidate_path.display()));
    let comparison = compare_reports(&baseline, &candidate);
    let md = comparison.render_markdown();
    println!("{md}");
    if let Some(out_dir) = non_empty_env_path("SHAMAN_VISUAL_EVAL_OUT") {
        fs::create_dir_all(&out_dir).expect("create comparison output directory");
        fs::write(out_dir.join("comparison.md"), &md).expect("write comparison.md");
        let json = serde_json::to_string_pretty(&comparison).expect("serialize comparison");
        fs::write(out_dir.join("comparison.json"), format!("{json}\n"))
            .expect("write comparison.json");
    }
}

async fn run_one_scenario(
    client: &mut ManagedClient,
    provider: &str,
    model_id: &ModelId,
    spec: &ScenarioSpec,
    deadline: Duration,
    out_dir: &Path,
) -> ScenarioRunRecord {
    let started = Instant::now();
    let workspace = spec
        .create_scratch_repository()
        .expect("create scratch repository for evaluation scenario");

    let created = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new(provider),
                model: model_id.clone(),
                options: Vec::new(),
            }),
            execution_directory: ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: spec.prompt.to_owned(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .await;

    let created = match created {
        Ok(snapshot) => snapshot,
        Err(err) => {
            return failed_record(
                provider,
                model_id,
                spec,
                started.elapsed(),
                format!("create_session failed: {err}"),
            );
        }
    };

    let session_id = created.session.id;
    let mut feed = match client.subscribe_session(session_id).await {
        Ok(feed) => feed,
        Err(err) => {
            return failed_record(
                provider,
                model_id,
                spec,
                started.elapsed(),
                format!("subscribe_session failed: {err}"),
            );
        }
    };

    let (snapshot, run_error) = match timeout(deadline, async {
        loop {
            let snap = client
                .read_session(session_id)
                .await
                .map_err(|err| format!("read_session failed: {err}"))?;
            if let Some(intervention) = pending_intervention(&snap) {
                return Ok((snap, Some(intervention)));
            }
            if snap.working_since().is_none()
                && !snap.turns.is_empty()
                && snap.turns.iter().all(|turn| turn.status.is_terminal())
            {
                return Ok((snap, None));
            }
            tokio::select! {
                ev = feed.next() => {
                    match ev {
                        Some(Ok(_)) => {}
                        Some(Err(err)) => return Err(format!("session stream error: {err}")),
                        None => return Err("session stream closed unexpectedly".to_owned()),
                    }
                }
                ev = client.next() => {
                    if ev.is_none() {
                        return Err("managed client disconnected".to_owned());
                    }
                }
            }
        }
    })
    .await
    {
        Ok(Ok((snap, maybe_err))) => (snap, maybe_err),
        Ok(Err(err)) => (
            client.read_session(session_id).await.unwrap_or(created),
            Some(err),
        ),
        Err(_) => (
            client.read_session(session_id).await.unwrap_or(created),
            Some(format!("scenario timed out after {}s", deadline.as_secs())),
        ),
    };

    let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    let slug = format!(
        "{}-{}-{}",
        sanitize_slug(provider),
        sanitize_slug(model_id.as_str()),
        spec.id.as_str()
    );
    let artifacts_dir = out_dir.join("artifacts").join(&slug);
    let _ = fs::create_dir_all(&artifacts_dir);

    let transcript_path = artifacts_dir.join("transcript.json");
    let saved_transcript = serde_json::to_string_pretty(&snapshot)
        .ok()
        .and_then(|json| fs::write(&transcript_path, format!("{json}\n")).ok())
        .map(|()| relative_display(out_dir, &transcript_path));

    let session_visuals = SessionVisuals::of(&snapshot);
    let mut doc_inputs = Vec::new();
    let mut published_artifacts = Vec::new();

    for entry in session_visuals.entries() {
        let vis = &entry.visual;
        let vis_id = &vis.visual_id;

        let doc_path = match client.fetch_visual_document(session_id, vis_id).await {
            Ok((_mime, bytes)) => {
                let html = String::from_utf8_lossy(&bytes).into_owned();
                doc_inputs.push(PublishedDocumentInput {
                    visual_id: vis_id.clone(),
                    html: html.clone(),
                });
                let path = artifacts_dir.join(format!("{vis_id}.html"));
                fs::write(&path, html.as_bytes())
                    .ok()
                    .map(|()| relative_display(out_dir, &path))
            }
            Err(_) => None,
        };

        let still_path = match client.fetch_visual_still(session_id, vis_id).await {
            Ok((_mime, bytes)) => {
                let path = artifacts_dir.join(format!("{vis_id}.png"));
                fs::write(&path, &bytes)
                    .ok()
                    .map(|()| relative_display(out_dir, &path))
            }
            Err(_) => None,
        };

        let export_path = match client.fetch_visual_export(session_id, vis_id).await {
            Ok((_mime, bytes)) => {
                let path = artifacts_dir.join(format!("{vis_id}.export.html"));
                fs::write(&path, &bytes)
                    .ok()
                    .map(|()| relative_display(out_dir, &path))
            }
            Err(_) => None,
        };

        published_artifacts.push(PublishedVisualArtifact {
            visual_id: vis_id.as_str().to_owned(),
            title: vis.title.clone(),
            description: vis.description.clone(),
            viewport_width: vis.measurements.viewport_width,
            content_width: vis.measurements.content_width,
            content_height: vis.measurements.content_height,
            captured_height: vis.measurements.captured_height,
            document_path: doc_path,
            still_path,
            export_path,
        });
    }

    let workspace_outcome = if spec.verifies_cargo_test {
        WorkspaceOutcome {
            cargo_test_passed: Some(run_workspace_cargo_test(workspace.path())),
        }
    } else {
        WorkspaceOutcome::default()
    };

    let (observations, scores) = evaluate_session(spec, &snapshot, &doc_inputs, &workspace_outcome);
    let actual_models = extract_actual_models(&snapshot);
    let final_answer_excerpt = extract_answer_excerpt(&snapshot, 400);

    let mut record = ScenarioRunRecord {
        provider: provider.to_owned(),
        requested_model: model_id.as_str().to_owned(),
        actual_models,
        scenario_id: spec.id,
        scenario_title: spec.title.to_owned(),
        prompt: spec.prompt.to_owned(),
        elapsed_ms,
        observations,
        scores,
        score_earned: 0,
        score_possible: 0,
        score_percent: 0.0,
        error: run_error,
        final_answer_excerpt,
        transcript_path: saved_transcript,
        published_visuals: published_artifacts,
        human_review: None,
    };
    record.recompute_totals();
    record
}

fn failed_record(
    provider: &str,
    model_id: &ModelId,
    spec: &ScenarioSpec,
    elapsed: Duration,
    error: String,
) -> ScenarioRunRecord {
    let empty_snapshot = super::empty_snapshot();
    let (observations, scores) =
        evaluate_session(spec, &empty_snapshot, &[], &WorkspaceOutcome::default());
    let mut record = ScenarioRunRecord {
        provider: provider.to_owned(),
        requested_model: model_id.as_str().to_owned(),
        actual_models: Vec::new(),
        scenario_id: spec.id,
        scenario_title: spec.title.to_owned(),
        prompt: spec.prompt.to_owned(),
        elapsed_ms: elapsed.as_millis().min(u128::from(u64::MAX)) as u64,
        observations,
        scores,
        score_earned: 0,
        score_possible: 0,
        score_percent: 0.0,
        error: Some(error),
        final_answer_excerpt: String::new(),
        transcript_path: None,
        published_visuals: Vec::new(),
        human_review: None,
    };
    record.recompute_totals();
    record
}

fn pending_intervention(snapshot: &SessionSnapshot) -> Option<String> {
    snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Approval { approval, .. } => {
                Some(format!("raised unexpected approval: {approval:?}"))
            }
            Activity::Questionnaire { questionnaire, .. } => Some(format!(
                "raised unexpected questionnaire: {questionnaire:?}"
            )),
            _ => None,
        })
}

fn extract_actual_models(snapshot: &SessionSnapshot) -> Vec<String> {
    let mut models = Vec::new();
    for turn in &snapshot.turns {
        for share in &turn.model_shares {
            let name = share.model.as_str().to_owned();
            if !name.is_empty() && !models.contains(&name) {
                models.push(name);
            }
        }
    }
    if models.is_empty() {
        for turn in &snapshot.turns {
            if let Some(agent) = &turn.agent {
                let name = agent.selection.model.as_str().to_owned();
                if !name.is_empty() && !models.contains(&name) {
                    models.push(name);
                }
            }
        }
    }
    models
}

fn extract_answer_excerpt(snapshot: &SessionSnapshot, max_chars: usize) -> String {
    let text = snapshot
        .messages
        .iter()
        .filter(|m| {
            m.role == MessageRole::Agent
                && matches!(
                    m.status,
                    MessageStatus::Completed | MessageStatus::Streaming
                )
        })
        .map(|m| m.content.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", &collapsed[..cut]),
        None => collapsed,
    }
}

fn build_runtimes(providers: &[String]) -> Vec<Arc<dyn ProviderRuntime>> {
    let mut out: Vec<Arc<dyn ProviderRuntime>> = Vec::new();
    for provider in providers {
        match provider.as_str() {
            "claude" => out.push(Arc::new(ClaudeRuntime::from_environment())),
            "codex" => out.push(Arc::new(CodexRuntime::from_environment())),
            "copilot" => out.push(Arc::new(CopilotRuntime::from_environment())),
            _ => {}
        }
    }
    out
}

fn resolve_provider_model(
    catalog: &ModelCatalog,
    provider: &str,
    override_model: Option<&String>,
) -> Result<ModelId, String> {
    let Some(entry) = catalog
        .providers
        .iter()
        .find(|p| p.provider == ProviderId::new(provider))
    else {
        return Err("provider not hosted in evaluation server".to_owned());
    };
    match &entry.status {
        ProviderCatalogStatus::Unavailable {
            reason:
                reason @ (ProviderUnavailability::NotInstalled | ProviderUnavailability::NotSignedIn),
            message,
            fix,
        } => {
            return Err(format!("{}: {message}; {fix}", reason.label()));
        }
        ProviderCatalogStatus::Unavailable { message, .. }
        | ProviderCatalogStatus::Failed { message } => {
            return Err(format!("catalog error: {message}"));
        }
        _ => {}
    }

    let available = |m: &&ModelDescriptor| m.availability == ModelAvailability::Available;
    if let Some(requested) = override_model {
        if let Some(found) = entry
            .models
            .iter()
            .filter(available)
            .find(|m| m.id.as_str() == requested.as_str())
        {
            return Ok(found.id.clone());
        }
        return Err(format!(
            "requested model override `{requested}` is not available for {provider}"
        ));
    }

    entry
        .models
        .iter()
        .filter(available)
        .find(|m| m.is_default)
        .or_else(|| entry.models.iter().find(available))
        .map(|m| m.id.clone())
        .ok_or_else(|| format!("{provider} offered no available models"))
}

fn provider_cli_spec(provider: &str) -> (&'static str, &'static str) {
    match provider {
        "claude" => ("SHAMAN_CLAUDE_PATH", "claude"),
        "codex" => ("SHAMAN_CODEX_PATH", "codex"),
        "copilot" => ("SHAMAN_COPILOT_PATH", "copilot"),
        _ => ("", ""),
    }
}

fn cli_version(variable: &str, name: &str) -> String {
    let executable = std::env::var_os(variable)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| name.into());
    match Command::new(&executable).arg("--version").output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        }
        Ok(output) => format!(
            "{} --version failed: {}",
            Path::new(&executable).display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(err) => format!("{} cannot run: {err}", Path::new(&executable).display()),
    }
}

fn current_git_revision() -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let rev = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!rev.is_empty()).then_some(rev)
}

fn run_workspace_cargo_test(workspace: &Path) -> bool {
    let target_dir = workspace.join("target");
    Command::new("cargo")
        .arg("test")
        .arg("--offline")
        .current_dir(workspace)
        .env("CARGO_TARGET_DIR", target_dir)
        .output()
        .is_ok_and(|output| output.status.success())
}

fn resolve_output_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_owned();
    }
    let stamp = Timestamp::now().as_second().to_string();
    std::env::temp_dir().join(format!("shaman-visual-eval-{stamp}"))
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

fn relative_display(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn trace_server_when_asked() {
    if let Ok(filter) = std::env::var("SHAMAN_LOG") {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(std::io::stderr)
            .try_init();
    }
}
