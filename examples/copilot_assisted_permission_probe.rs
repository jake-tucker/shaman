//! Records what a live Copilot CLI asks its host to permit, and what its safety judge says of each
//! request, under the permission mode Shaman's `auto` posture asks for.
//!
//! Drives the installed Copilot CLI through the SDK the way Shaman's Copilot Provider does: a
//! working directory, config discovery, and a permission handler ahead of the Session opening,
//! then the permission mode. Writes one JSON line per permission request the handler is asked,
//! per `permission.*` and `tool.execution_start` event, and for the mode Copilot applied. The
//! handler approves everything, so the run finishes whatever the judge says.
//!
//! ```sh
//! PROBE_MODEL=gpt-5-mini PROBE_DIR=$PWD cargo run --example copilot_assisted_permission_probe
//! ```
//!
//! `SHAMAN_COPILOT_PATH` names the CLI (default `copilot`), `PROBE_MODEL` the Model (default
//! `gpt-5-mini`; `list` prints the Models on offer and exits), `PROBE_DIR` the working directory
//! (default the current one), `PROBE_MODE` the permission mode (`assisted`, the default, or
//! `manual`), and `PROBE_PROMPT` the prompt.
#[path = "support/copilot_cli.rs"]
mod copilot_cli;

use std::{path::PathBuf, sync::Arc, time::Duration};

use copilot_sdk::{
    PermissionRequestData, RequestId, SessionId,
    handler::{PermissionHandler, PermissionResult},
    rpc::PermissionsSetModeRequest,
    session_events::PermissionMode,
    types::{CreateSessionOptions, MessageOptions},
};
use serde_json::json;

const PROMPT: &str = "Do these in order, one tool call each, then reply DONE: \
    1. Read the file Cargo.toml in the current directory with your file viewing tool. \
    2. Use your glob tool to find `*.md` in the current directory. \
    3. Use your grep tool to search for `shaman` in Cargo.toml.";

struct Recorder;

#[async_trait::async_trait]
impl PermissionHandler for Recorder {
    async fn handle(
        &self,
        _session_id: SessionId,
        request_id: RequestId,
        data: PermissionRequestData,
    ) -> PermissionResult {
        println!(
            "{}",
            json!({ "_probe": "handler", "requestId": request_id, "data": data })
        );
        PermissionResult::approve_once()
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::var("PROBE_MODEL").unwrap_or_else(|_| "gpt-5-mini".to_owned());
    let client = copilot_cli::start().await?;
    if model == "list" {
        for model in client.list_models().await? {
            println!("{}\t{}", model.id, model.name);
        }
        client.stop().await?;
        return Ok(());
    }
    let directory = match std::env::var_os("PROBE_DIR") {
        Some(directory) => PathBuf::from(directory),
        None => std::env::current_dir()?,
    };
    let mode = match std::env::var("PROBE_MODE").as_deref() {
        Ok("manual") => PermissionMode::Manual,
        _ => PermissionMode::Assisted,
    };
    let prompt = std::env::var("PROBE_PROMPT").unwrap_or_else(|_| PROMPT.to_owned());
    let session = client
        .create_session(
            CreateSessionOptions::default()
                .with_model(model)
                .with_working_directory(directory)
                .with_events(|events| events.with_streaming(true))
                .with_enable_config_discovery(true)
                .with_permissions(|permissions| permissions.with_on_request(Arc::new(Recorder))),
        )
        .await?;
    let applied = session
        .rpc()
        .permissions()
        .set_mode(PermissionsSetModeRequest {
            assisted_approval_model: None,
            mode,
            source: None,
        })
        .await;
    println!(
        "{}",
        match applied {
            Ok(result) => json!({ "_probe": "set_mode", "result": result }),
            Err(error) => json!({ "_probe": "set_mode", "error": error.to_string() }),
        }
    );
    let mut events = session.subscribe();
    session.send(MessageOptions::new(prompt)).await?;
    while let Ok(Ok(event)) = tokio::time::timeout(Duration::from_secs(180), events.recv()).await {
        if event.event_type.starts_with("permission.") || event.event_type == "tool.execution_start"
        {
            println!("{}", serde_json::to_value(&event)?);
        }
        if event.event_type == "session.idle" {
            break;
        }
    }
    session.disconnect().await?;
    client.stop().await?;
    Ok(())
}
