//! The timers the runtime keeps for a Client: a grace per Origin lost, the
//! one-shot delays of a Session opening and a Subagent tree arriving, and
//! the tick of what moves of its own accord.

use std::{
    collections::BTreeSet,
    future::pending,
    pin::Pin,
    time::{Duration, Instant},
};

use shaman_protocol::Outlook;
use tokio::time::Sleep;

/// Arms a grace period for every Origin still owed one, and gives up the one
/// held for any Origin no longer owed it — because it answered again, or
/// because its grace has already been served. Each loss is held back from the
/// reader for a grace of its own, once.
pub(crate) fn sync_reconnect_grace(
    armed: &mut Vec<(Outlook, Pin<Box<Sleep>>)>,
    awaiting: &BTreeSet<Outlook>,
    grace: Duration,
) {
    armed.retain(|(outlook, _)| awaiting.contains(outlook));
    for outlook in awaiting {
        if armed.iter().any(|(armed, _)| armed == outlook) {
            continue;
        }
        armed.push((outlook.clone(), Box::pin(tokio::time::sleep(grace))));
    }
}

/// The next grace period to come due. Every grace is the same length, so the
/// one armed first is always the one that fires first and waiting on the front
/// of the queue waits on all of them.
pub(crate) async fn wait_for_reconnect_grace(grace: &mut [(Outlook, Pin<Box<Sleep>>)]) -> Outlook {
    match grace.first_mut() {
        Some((outlook, grace)) => {
            grace.as_mut().await;
            outlook.clone()
        }
        None => pending().await,
    }
}

/// Keeps exactly one wakeup at `wanted`. Ordinary events do not move the
/// deadline, while its passing, its being given up and a newer one wanted
/// respectively drop or replace it.
pub(crate) fn sync_deadline(
    armed: &mut Option<(Instant, Pin<Box<Sleep>>)>,
    wanted: Option<Instant>,
) {
    if armed.as_ref().map(|(deadline, _)| *deadline) == wanted {
        return;
    }
    *armed = wanted.map(|deadline| {
        (
            deadline,
            Box::pin(tokio::time::sleep_until(deadline.into())),
        )
    });
}

pub(crate) async fn wait_for_deadline(delay: &mut Option<(Instant, Pin<Box<Sleep>>)>) {
    match delay {
        Some((_, delay)) => delay.as_mut().await,
        None => pending().await,
    }
}

pub(crate) async fn wait_for_tick(tick: &mut Option<Pin<Box<Sleep>>>) {
    match tick {
        Some(tick) => tick.as_mut().await,
        None => pending().await,
    }
}

#[cfg(test)]
mod tests;
