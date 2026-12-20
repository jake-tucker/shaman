//! Runs one Turn under Copilot's `auto` Approval Posture through a real Shaman Server and the
//! installed Copilot CLI, and reports every Approval the Turn asked its reader for.
//!
//! The Turn reads, searches and lists inside its own working directory, which Copilot's safety
//! judge recommends approving, so a healthy run asks nothing. Each Approval that does ask is
//! printed and accepted, so the run finishes either way and exits non-zero when any asked. The
//! Prompt spends real AI Credits, so the run is gated:
//!
//! ```sh
//! SHAMAN_AUTO_POSTURE_LIVE=1 PROBE_MODEL=gpt-5-mini cargo run --example copilot_auto_posture_live
//! ```
//!
//! `SHAMAN_COPILOT_PATH` names the CLI (default `copilot`), `PROBE_MODEL` the Model (default
//! `gpt-5-mini`), and `PROBE_DIR` the working directory (default the current one). What Copilot
//! asked and what its judge said of each request is `copilot_assisted_permission_probe`'s to show.
use std::{collections::HashSet, path::PathBuf, process::ExitCode, sync::Arc, time::Duration};

use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        Activity, AgentSelection, ApprovalPosture, CopilotPermissions, CreateSessionRequest,
        Decision, ExecutionDirectory, InitialPrompt, ModelId, PromptId, ProviderId, TurnStatus,
    },
    provider::CopilotRuntime,
    server::{self, ServerConfig},
};

type Failure = Box<dyn std::error::Error>;

/// Set to `1` to run: a bare `cargo run --example` spends nothing.
const GATE: &str = "SHAMAN_AUTO_POSTURE_LIVE";
const CHANNEL: &str = "auto-posture-live";
const PROMPT: &str = "Do these in order, one tool call each, then reply DONE: \
    1. Read the file Cargo.toml in the current directory with your file viewing tool. \
    2. Use your glob tool to find `*.md` in the current directory. \
    3. Use your grep tool to search for `shaman` in Cargo.toml.";

#[tokio::main]
async fn main() -> Result<ExitCode, Failure> {
    if std::env::var(GATE).as_deref() != Ok("1") {
        eprintln!("set {GATE}=1 to run: the Prompt spends real AI Credits");
        return Ok(ExitCode::SUCCESS);
    }
    let model = std::env::var("PROBE_MODEL").unwrap_or_else(|_| "gpt-5-mini".to_owned());
    let workspace = match std::env::var_os("PROBE_DIR") {
        Some(directory) => PathBuf::from(directory),
        None => std::env::current_dir()?,
    };
    let (state, data, config) = (
        tempfile::tempdir()?,
        tempfile::tempdir()?,
        tempfile::tempdir()?,
    );
    let server = server::spawn_with_provider(
        ServerConfig::new(state.path(), CHANNEL)?
            .with_data_dir(data.path())
            .with_config_dir(config.path()),
        Arc::new(CopilotRuntime::from_environment()),
    )
    .await?;
    let client = ManagedClient::connect(
        ManagedClientConfig::new(state.path(), CHANNEL)?.with_data_dir(data.path()),
    )
    .await?;

    let session_id = client
        .create_session(CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(AgentSelection {
                provider: ProviderId::new("copilot"),
                model: ModelId::new(model),
                options: Vec::new(),
            }),
            execution_directory: ExecutionDirectory { path: workspace },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: PROMPT.to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: Some(ApprovalPosture::Copilot {
                permissions: CopilotPermissions::Auto,
            }),
        })
        .await?
        .session
        .id;

    let mut asked = HashSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    let snapshot = loop {
        let snapshot = client.read_session(session_id).await?;
        for pending in &snapshot.pending_approvals {
            if asked.insert(*pending) {
                client
                    .submit_decision(session_id, *pending, Decision::Accept)
                    .await?;
            }
        }
        if snapshot
            .turns
            .first()
            .is_some_and(|turn| turn.status != TurnStatus::Active)
        {
            break snapshot;
        }
        if tokio::time::Instant::now() > deadline {
            return Err("the Turn did not settle".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    println!("Turn status: {:?}", snapshot.turns[0].status);
    let mut approvals = 0;
    for activity in &snapshot.activities {
        match activity {
            Activity::Approval { approval, .. } => {
                approvals += 1;
                println!("asked: {:?} ({:?})", approval.subject, approval.reason);
            }
            Activity::ToolCall { .. } | Activity::Command { .. } => {
                println!("ran: {}", serde_json::to_string(activity)?);
            }
            _ => {}
        }
    }
    println!("Approvals asked: {approvals}");
    drop(client);
    server.shutdown().await?;
    Ok(if approvals == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
