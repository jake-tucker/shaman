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
use std::{io, net::SocketAddr, path::Path, sync::Weak, time::Duration};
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
            "endpoint": packets.udp_endpoint,
            "advertised": packets.advertised,
            "last_data_from":{"joining":packets.last_udp[0],"serving":packets.last_udp[1]},
            "validation": if packets.udp_endpoint.is_some() {"per_leg"}else if packets.advertised.is_some() {"degraded"}else{"disabled"},
            "fallback": if packets.advertised.is_some() {"websocket"}else{"disabled"},
        },
        "traffic":relay.connection_log.status(),
        "pressure":load,
    })
}

// A vanished or unauthorized client costs only its own request. Back
// off on resource errors so a persistent failure cannot spin the relay.
async fn retry_accept(error: io::Error) {
    use io::ErrorKind::*;
    match error.kind() {
        ConnectionAborted | ConnectionReset | NotConnected | BrokenPipe | Interrupted
        | UnexpectedEof | PermissionDenied => tokio::task::yield_now().await,
        kind => {
            tracing::warn!(?kind, "could not accept local status client, retrying");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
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
                Err(error) => {
                    tokio::select! {
                        _ = stopping.changed() => break,
                        () = retry_accept(error) => continue,
                    }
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
    let udp = &s["udp"];
    let udp_status = match udp["endpoint"].as_str() {
        None if udp["advertised"].is_string() => "UDP degraded, using WebSocket".to_string(),
        None => "UDP endpoint, validation and fallback  disabled".to_string(),
        Some(addr) => format!(
            "UDP at {addr}, last data received over UDP from {} joining, {} serving, advertised {}, per-leg validation with WebSocket fallback",
            udp["last_data_from"]["joining"],
            udp["last_data_from"]["serving"],
            udp["advertised"].as_str().unwrap_or_default()
        ),
    };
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
        {udp_status}\n\
        Forwarded bytes  {} joining, {} serving\n\
        Completed joins  {outcomes}\n\
        Log slots available  {} of {} (failed {})\n\
        Limits  {} connections, {} joins per account, {} pending per destination\n\
        Connections shed  {}, UDP datagrams shed  {}\n\
        Joins  {} capped, {} busy, {} timed out\n\
        Proofs  {} invalid, {} waiting, {} shed, {} timed out",
        s["listen"].as_str().context("missing listen address")?,
        s["public_address"]
            .as_str()
            .context("missing public address")?,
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
        pressure["udp_datagrams_shed"],
        pressure["joins_account_capped"],
        pressure["joins_busy_destination"],
        pressure["joins_timed_out"],
        proofs["invalid_proof"],
        proofs["waiting"],
        proofs["shed"],
        proofs["timed_out"]
    ))
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn status_retries_client_failures_without_the_listener_backoff() {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, NotConnected, PermissionDenied};
    let start = tokio::time::Instant::now();
    for kind in [ConnectionReset, NotConnected, BrokenPipe, PermissionDenied] {
        retry_accept(kind.into()).await;
    }
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[cfg(test)]
#[tokio::test]
async fn status_survives_a_client_closing_before_the_server_accepts() {
    use crate::{RelayConfig, ScriptedProvider, start};
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("relay.db");
    let config = RelayConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        &database,
        "https://relay.example",
    );
    let relay = start(config, std::sync::Arc::new(ScriptedProvider::new()))
        .await
        .unwrap();

    // On this single-thread runtime the Windows pipe can be opened and
    // closed before the listener first polls ConnectNamedPipe.
    let path = key(&database).unwrap();
    drop(local::connect(&path).await.unwrap());
    #[cfg(unix)]
    let mut client = local::connect(&path).await.unwrap();
    #[cfg(windows)]
    let mut client = timeout(Duration::from_millis(500), async {
        loop {
            match local::connect(&path).await {
                Err(e)
                    if e.raw_os_error()
                        == Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32) =>
                {
                    tokio::task::yield_now().await
                }
                result => break result.unwrap(),
            }
        }
    })
    .await
    .unwrap();
    let mut bytes = Vec::new();
    timeout(Duration::from_millis(500), client.read_to_end(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(snapshot["listen"], relay.address().to_string());
    relay.shutdown().await.unwrap();
}
