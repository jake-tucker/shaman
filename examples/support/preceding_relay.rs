//! Built only in the pinned preceding-floor checkout. Establish synthetic
//! logins on its exact relay wire before upgrading the relay in place.
use anyhow::{Context, Result, ensure};
use shaman_relay::{Admission, Identity, RelayConfig, ScriptedProvider};
use std::{io::BufRead, net::SocketAddr, sync::Arc};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let db = std::path::PathBuf::from(args.next().context("missing database")?);
    let addr: SocketAddr = args
        .next()
        .context("missing address")?
        .to_string_lossy()
        .parse()?;
    ensure!(addr.ip().is_loopback());
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
    provider.set_name("cutover-user", Some("cutover-acct"));
    let config = RelayConfig::new(addr, db, format!("http://{addr}"))
        .with_connection_log(std::io::sink())
        .with_admission(Admission::nobody().with_named_users(["cutover-user"]));
    let relay = shaman_relay::start(config, provider.clone()).await?;
    println!("ready");
    for code in std::io::stdin().lock().lines() {
        ensure!(provider.approve(
            &code?,
            Identity {
                subject: "cutover-acct".into(),
                username: "cutover-user".into(),
            }
        ));
    }
    relay.shutdown().await
}
