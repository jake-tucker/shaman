//! One owner per direct connection. A change of viewer never transfers
//! subscription ownership. Only the multipath coordinator changes schedulers.
use super::{ClientPaths, PacketPath};
use shaman_pairing::{PacketDemand, Wanted};
use tokio::sync::watch;

fn notify(demand: &PacketDemand) {
    demand.changes.send_modify(|n| *n = n.wrapping_add(1));
}

fn permitted(demand: &PacketDemand, addr: &str, promoted: bool) -> bool {
    (promoted || (demand.foreground && demand.viewing))
        && demand.relay.as_deref() == Some(addr)
        && demand.ways.packet_login(addr)
}

async fn prepare(paths: &ClientPaths, demand: &PacketDemand, relay: String) -> Option<PacketPath> {
    let (_interest, wanted) = watch::channel(());
    let leg = demand
        .ways
        .join_packet(relay.clone(), demand.server, Wanted(wanted))
        .await?;
    if !demand.ways.packet_login(&relay) {
        let _ = leg.release().await;
        return None;
    }
    paths.install(leg).await.ok()
}

pub(crate) async fn follow_viewing(paths: ClientPaths, mut demand: watch::Receiver<PacketDemand>) {
    let mut observed = paths.handle.observed.clone();
    let mut lease: Option<(String, PacketPath)> = None;
    let mut network = demand.borrow().network;
    loop {
        let current = demand.borrow_and_update().clone();
        let promoted = observed.borrow_and_update().relay_primary;
        let viewing = current.viewing && current.foreground;
        if lease
            .as_ref()
            .is_some_and(|(addr, _)| !permitted(&current, addr, promoted))
        {
            lease = None;
        }
        if network != current.network {
            network = current.network;
            if current.foreground
                && let Ok(snapshot) = paths.handle.snapshot().await
            {
                if let Some(id) = snapshot.active_primary {
                    let _ = paths.handle.mark_path_doubtful(id).await;
                }
                if promoted
                    && viewing
                    && let Some(direct) = snapshot
                        .routes
                        .iter()
                        .find(|r| r.owner.is_direct() && r.is_validated_permitted_survivor())
                {
                    tokio::select! {
                        _ = paths.handle.revalidate_and_switch_back(direct.route_id) => {},
                        changed = demand.changed() => if changed.is_err() { return; } else { continue; }
                    }
                }
            }
        }
        if viewing
            && !promoted
            && lease.is_none()
            && !paths.has_validated_backup()
            && let Some(addr) = current.relay.clone()
        {
            tokio::select! {
                biased;
                changed = demand.changed() => if changed.is_err() { return; } else { continue; },
                result = prepare(&paths, &current, addr.clone()) => {
                    lease = result.map(|path| (addr,path));
                }
            }
        }
        let loss = async {
            match &mut lease {
                Some((_, path)) => (&mut path.loss).await.ok(),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            lost = loss => {
                notify(&current);
                // Keep ownership across the fresh proof. An explicit close
                // drops the sender instead, and can never be recovered.
                let Some(lost) = lost else {
                    lease = None;
                    if demand.changed().await.is_err() { return; }
                    continue;
                };
                let (addr, mut path) = lease.take().unwrap();
                if current.foreground {
                    let recover = async {
                        let leg = lost.reprove().await.ok()?;
                        path.replace(leg).ok()?;
                        let (id,_) = paths.open_replacement(&path, promoted).await.ok()?;
                        paths.handle.wait_validated_both_ends(id).await.ok()?;
                        Some(path)
                    };
                    // Reproof consumes a single-use credential. Keep polling the
                    // same future while the route is still wanted, including
                    // when the last viewer leaves a promoted primary.
                    tokio::pin!(recover);
                    loop {
                        tokio::select! {
                            biased;
                            changed = demand.changed() => {
                                if changed.is_err() { return; }
                                let latest = demand.borrow();
                                if !latest.foreground || !permitted(&latest, &addr, promoted) {
                                    break;
                                }
                            },
                            recovered = &mut recover => {
                                lease = recovered.map(|path| (addr, path));
                                break;
                            },
                        }
                    }
                }
            },
            changed = demand.changed() => if changed.is_err() { return; },
            changed = observed.changed() => {
                if changed.is_err() { return; }
                notify(&current);
            },
        }
    }
}
