//! One owner per packet connection. A change of viewer never transfers
//! subscription ownership. Only the multipath coordinator changes schedulers.
use super::{ClientPaths, PacketPath};
use shaman_pairing::{PacketDemand, RelayStandby, Wanted};
use tokio::sync::watch;

fn notify(demand: &Option<PacketDemand>) {
    let Some(demand) = demand else { return };
    demand.changes.send_modify(|n| *n = n.wrapping_add(1));
}

fn permitted(demand: &Option<PacketDemand>, addr: &str, needed: bool) -> bool {
    // A relay dial owns its primary before the first viewing report.
    let Some(demand) = demand else {
        return needed;
    };
    (needed || (demand.foreground && demand.standby != RelayStandby::Disabled))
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

/// Network recovery cannot wait for a relay's single-use proof to finish.
/// A newer report cancels the lookup without cancelling that proof.
pub(crate) async fn follow_network(
    handle: crate::ClientMultipathHandle,
    mut demand: watch::Receiver<Option<PacketDemand>>,
) {
    loop {
        let current = demand.borrow_and_update().clone();
        if let Some(report) = current.filter(|r| r.foreground && handle.needs_resume(r.network)) {
            let resume = async {
                let promoted = handle.observed.borrow().relay_primary;
                let addresses = if promoted {
                    None
                } else {
                    super::shared::sources::local_addresses().await
                };
                let outcome = handle.resume_network(report.network, addresses).await?;
                if outcome == crate::NetworkResume::Applied
                    && promoted
                    && report.upgrades
                    && let Ok(snapshot) = handle.snapshot().await
                    && let Some(direct) = snapshot
                        .routes
                        .iter()
                        .find(|r| r.owner.is_direct() && r.is_validated_permitted_survivor())
                {
                    let _ = handle.revalidate_and_switch_back(direct.route_id).await;
                }
                Ok::<_, crate::MultipathError>(())
            };
            tokio::select! {
                biased;
                changed = demand.changed() => if changed.is_err() { return; } else { continue; },
                result = resume => if result.is_err() { return; }
            }
        }
        if demand.changed().await.is_err() {
            return;
        }
    }
}

fn attach_current_report(paths: &ClientPaths, demand: &watch::Receiver<Option<PacketDemand>>) {
    // A new leg may already have completed its first size check. Hold the
    // current demand through attachment so a roam cannot reassign it.
    if let Some(active) = demand.borrow().as_ref().filter(|d| d.foreground) {
        paths.attach_report(active);
    }
}

pub(crate) async fn follow_viewing(
    paths: ClientPaths,
    mut demand: watch::Receiver<Option<PacketDemand>>,
    mut lease: Option<PacketPath>,
) {
    let mut observed = paths.handle.observed.clone();
    loop {
        let current = demand.borrow_and_update().clone();
        let (keep_lease, can_join) = {
            let status = observed.borrow_and_update();
            let keep = lease.as_ref().is_none_or(|path| {
                permitted(
                    &current,
                    &path.relay,
                    status.owns_recovery_reserve(path.route.owner),
                )
            });
            (keep, !status.relay_primary && status.standby_credit)
        };
        if !keep_lease {
            lease = None;
            notify(&current);
        }
        // Wait for both a path ID and a peer CID before spending a
        // relay join. The coordinator still checks at allocation.
        if can_join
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
        attach_current_report(&paths, &demand);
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
                let owner = path.route.owner;
                if current.as_ref().is_none_or(|d| d.foreground) {
                    let recovery_demand = demand.clone();
                    let recovery_status = observed.clone();
                    let recover = async {
                        paths.handle.replenish_relay_credit(owner).await?;
                        let leg = lost.reprove().await.ok()?;
                        path.replace(leg).ok()?;
                        attach_current_report(&paths, &recovery_demand);
                        if recovery_status.borrow().owns_recovery_reserve(owner) {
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
                        if latest.as_ref().is_some_and(|d| !d.foreground)
                            || !permitted(&latest, &addr, observed.borrow().owns_recovery_reserve(owner))
                        {
                            break;
                        }
                    }
                }
            },
        }
    }
}
