//! Read-only process observations over local IPC. No request body,
//! public route, polling loop, database writes or retained snapshots.
#[cfg(unix)]
#[path = "status/unix.rs"]
mod local;
#[cfg(windows)]
#[path = "status/windows.rs"]
mod local;

use crate::connection::Relay;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, sync::Weak, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
    time::timeout,
};

const LIMIT: u64 = 16 * 1024;
const PATIENCE: Duration = Duration::from_secs(2);

fn key(database: &Path) -> Result<std::path::PathBuf> {
    database.canonicalize().context("locate the relay database")
}

pub(crate) fn snapshot(relay: &Relay, listen: SocketAddr) -> Value {
    let load = relay.workload_metrics();
    let packets = relay.packets.status();
    let byte_joins = load.active_joins.saturating_sub(packets.associations);
    json!({
        "scope":"process",
        "listen":listen,
        "public_address":relay.public_address,
        "byte_joins":byte_joins,
        "packet_associations":packets.associations,
        "packet_pending":packets.pending,
        "recovering_legs":{"joining":packets.recovering[0],"serving":packets.recovering[1]},
        "recoveries":packets.recoveries,
        "websocket_legs":{
            "joining":byte_joins+packets.associations-packets.recovering[0],
            "serving":byte_joins+packets.associations-packets.recovering[1],
        },
        "udp": {
            "endpoint": null,
            "validation": "disabled",
            "fallback": "disabled",
        },
        "traffic":relay.connection_log.status(),
        "pressure":load,
    })
}

pub(crate) fn serve(
    database: &Path,
    relay: Weak<Relay>,
    address: SocketAddr,
    mut stopping: tokio::sync::watch::Receiver<bool>,
) -> Result<JoinHandle<()>> {
    let mut listener = local::Listener::bind(&key(database)?).context("open local status")?;
    Ok(tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stopping.changed() => break,
                result = listener.accept() => result,
            };
            let mut stream = match accepted {
                Ok(stream) => stream,
                #[cfg(unix)]
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => continue,
                Err(error) => {
                    tracing::warn!(kind=?error.kind(),"local status unavailable");
                    break;
                }
            };
            let data = {
                let Some(relay) = relay.upgrade() else { break };
                snapshot(&relay, address).to_string()
            };
            // One bounded write at a time, holding no relay or shard lock.
            let _ = timeout(PATIENCE, stream.write_all(data.as_bytes())).await;
        }
    }))
}

/// Read the running process's observations as its local operator.
pub async fn status(database: &Path, json: bool) -> Result<String> {
    let key = key(database)?;
    let data = timeout(PATIENCE, async {
        let stream = local::connect(&key).await?;
        let mut data = Vec::new();
        stream.take(LIMIT + 1).read_to_end(&mut data).await?;
        Ok::<_, std::io::Error>(data)
    })
    .await
    .context("local status timed out")?
    .context("cannot read local status, check that the relay is running under this user")?;
    ensure!(data.len() <= LIMIT as usize, "local status too large");
    let s: Value = serde_json::from_slice(&data).context("invalid local status")?;
    if json {
        return Ok(s.to_string());
    }
    let legs = &s["websocket_legs"];
    let traffic = &s["traffic"];
    let pressure = &s["pressure"];
    let proofs = &pressure["verification"];
    let completed = traffic["completed"]
        .as_object()
        .context("missing outcome counts")?;
    let outcomes = if completed.is_empty() {
        "none".to_owned()
    } else {
        completed
            .iter()
            .map(|(reason, count)| format!("{} {count}", reason.replace('_', " ").escape_default()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Ok(format!(
        "Relay process at {} ({})\n\
        Byte joins  {}\n\
        Packet associations  {} ({} pending)\n\
        WebSocket legs  {} joining, {} serving\n\
        Recovering legs  {} joining, {} serving ({} recoveries)\n\
        UDP endpoint, validation and fallback  disabled\n\
        Forwarded bytes  {} joining, {} serving\n\
        Completed joins  {outcomes}\n\
        Log slots available  {} of {} (failed {})\n\
        Limits  {} connections, {} joins per account, {} pending per destination\n\
        Connections shed  {}\n\
        Joins  {} capped, {} busy, {} timed out\n\
        Proofs  {} invalid, {} waiting, {} shed, {} timed out",
        s["listen"],
        s["public_address"],
        s["byte_joins"],
        s["packet_associations"],
        s["packet_pending"],
        legs["joining"],
        legs["serving"],
        s["recovering_legs"]["joining"],
        s["recovering_legs"]["serving"],
        s["recoveries"],
        traffic["joining_bytes"],
        traffic["serving_bytes"],
        traffic["log_available"],
        traffic["log_capacity"],
        traffic["log_failed"],
        pressure["connections_at_once"],
        pressure["joined_connections_per_account"],
        pressure["pending_joins_per_destination"],
        pressure["connections_shed"],
        pressure["joins_account_capped"],
        pressure["joins_busy_destination"],
        pressure["joins_timed_out"],
        proofs["invalid_proof"],
        proofs["waiting"],
        proofs["shed"],
        proofs["timed_out"]
    ))
}
