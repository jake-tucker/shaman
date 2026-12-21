//! One owner per packet connection. A change of viewer never transfers
//! subscription ownership. Only the multipath coordinator changes schedulers.
use super::{ClientPaths, PacketPath};
use shaman_pairing::{PacketDemand, RelayStandby, Wanted};
use tokio::sync::watch;

fn notify(demand: &Option<PacketDemand>) {
    let Some(demand) = demand else { return };
    demand.changes.send_modify(|n| *n = n.wrapping_add(1));
}

fn permitted(demand: &Option<PacketDemand>, addr: &str, promoted: bool) -> bool {
    // A relay dial owns its primary before the first viewing report.
    let Some(demand) = demand else {
        return promoted;
    };
    (promoted || (demand.foreground && demand.standby != RelayStandby::Disabled))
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

pub(crate) async fn follow_viewing(
    paths: ClientPaths,
    mut demand: watch::Receiver<Option<PacketDemand>>,
    mut upgrades: watch::Receiver<Option<PacketDemand>>,
    mut lease: Option<PacketPath>,
) {
    let mut observed = paths.handle.observed.clone();
    let mut network = None;
    loop {
        let current = {
            // The adapter publishes both reports under the demand write
            // lock. Observe the matching upgrade generation before awaiting.
            let report = demand.borrow_and_update();
            upgrades.mark_unchanged();
            report.clone()
        };
        let promoted = observed.borrow_and_update().relay_primary;
        if lease
            .as_ref()
            .is_some_and(|path| !permitted(&current, &path.relay, promoted))
        {
            lease = None;
            notify(&current);
        }
        // Invalidate stale reflections immediately in the adapter, but only
        // consume a change here when the device can actually probe again.
        if let Some(report) = &current
            && *network.get_or_insert(report.network) != report.network
            && report.foreground
        {
            let resume = async {
                let addresses = if promoted {
                    None
                } else {
                    tokio::task::spawn_blocking(|| {
                        if_addrs::get_if_addrs().ok().map(|interfaces| {
                            interfaces
                                .into_iter()
                                .map(|interface| interface.ip())
                                .collect()
                        })
                    })
                    .await
                    .ok()
                    .flatten()
                };
                paths.handle.network_changed(addresses).await
            };
            tokio::select! {
                biased;
                changed = upgrades.changed() => if changed.is_err() { return; } else { continue; },
                result = resume => if result.is_err() { return; },
            }
            network = Some(report.network);
            if promoted
                && report.upgrades
                && let Ok(snapshot) = paths.handle.snapshot().await
                && let Some(direct) = snapshot
                    .routes
                    .iter()
                    .find(|r| r.owner.is_direct() && r.is_validated_permitted_survivor())
            {
                tokio::select! {
                    biased;
                    changed = upgrades.changed() => if changed.is_err() { return; } else { continue; },
                    _ = paths.handle.revalidate_and_switch_back(direct.route_id) => {},
                }
            }
        }
        if !promoted
            && lease.is_none()
            && !paths.has_validated_backup()
            && let Some(report) = &current
            && report.foreground
            && report.standby == RelayStandby::Proactive
            && let Some(addr) = report.relay.clone()
        {
            tokio::select! {
                biased;
                changed = demand.changed() => if changed.is_err() { return; } else { continue; },
                result = prepare(&paths, report, addr) => lease = result,
            }
        }
        let loss = async {
            match &mut lease {
                Some(path) => (&mut path.loss).await.ok(),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            changed = demand.changed() => if changed.is_err() { return; },
            changed = observed.changed() => {
                if changed.is_err() { return; }
                notify(&current);
            },
            lost = loss => {
                notify(&current);
                // Keep ownership across the fresh proof. An explicit close
                // drops the sender instead, and can never be recovered.
                let Some(lost) = lost else {
                    lease = None;
                    if demand.changed().await.is_err() { return; }
                    continue;
                };
                let mut path = lease.take().unwrap();
                let addr = path.relay.clone();
                if current.as_ref().is_none_or(|d| d.foreground) {
                    let recover = async {
                        let leg = lost.reprove().await.ok()?;
                        path.replace(leg).ok()?;
                        if paths.handle.observed.borrow().relay_primary {
                            let (id,_) = paths.open_replacement(&path, true).await.ok()?;
                            paths.handle.wait_validated_both_ends(id).await.ok()?;
                        } else {
                            // A recovered standby is speculative. Never spend
                            // the replacement credit while direct carries work.
                            paths.validate(&path).await.ok()?;
                        }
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
                            },
                            changed = observed.changed() => {
                                if changed.is_err() { return; }
                                notify(&demand.borrow());
                            },
                            recovered = &mut recover => {
                                lease = recovered;
                                break;
                            },
                        }
                        let latest = demand.borrow();
                        if latest.as_ref().is_some_and(|d| !d.foreground) || !permitted(&latest, &addr, observed.borrow().relay_primary) {
                                break;
                        }
                    }
                }
            },
        }
    }
}
