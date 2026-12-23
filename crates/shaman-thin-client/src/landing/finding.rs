//! A Landing brought to a Remote finding which Workspace of it to stand in, by
//! the rule every Client shares ([`shaman_client_model::landing::place`]).
//!
//! Nothing is decided while the Remote is out of reach, or it and the phone
//! can no longer work together: it goes on as the Remote comes back. A Landing
//! stood elsewhere meanwhile, as by its reader's choice, is moved by nothing
//! found for where it was.

use std::{sync::Weak, time::Duration};

use shaman_client::SessionCommandTimings;
use shaman_client_model::landing::place::{Finding, Found, KnownMachine, LastChosen, Way};
use shaman_protocol::{
    PeerCapability, ResolveWorkspaceRequest, SessionListItem, Workspace, distinct_workspaces,
};
use tokio::sync::watch;

use super::{LandingPlace, Landings, WindowLanding};
use crate::{
    acts,
    listing::{Answered, Listings, Machine},
};

/// Finds a Workspace for the Landing of `window` each time it comes to a
/// Remote without one, for as long as the window lives.
pub(crate) async fn follow(
    landings: Landings,
    window: Weak<WindowLanding>,
    listings: Listings,
    timings: SessionCommandTimings,
) {
    let Some(mut places) = window.upgrade().map(|window| window.moved()) else {
        return;
    };
    loop {
        let place = places.borrow_and_update().clone();
        let (Some(remote), Some(way)) = (place.remote, place.finding) else {
            if places.changed().await.is_err() {
                return;
            }
            continue;
        };
        tokio::select! {
            found = find(&landings, &listings, &remote, way, timings) => {
                let Some(window) = window.upgrade() else {
                    return;
                };
                if window.found(place.stands, found) {
                    landings.show();
                }
            }
            moved = places.wait_for(|now| now.stands != place.stands) => {
                if moved.is_err() {
                    return;
                }
            }
        }
    }
}

/// The Workspace the rule has a Landing that came to the Remote `remote` by
/// `way` stand in, or none where its reader is to choose one.
async fn find(
    landings: &Landings,
    listings: &Listings,
    remote: &str,
    way: Way,
    timings: SessionCommandTimings,
) -> Option<LandingPlace> {
    let mut finding = Finding::new(way);
    // Which Workspaces are of the Repository it leaves is judged by what the
    // Remote lists now.
    let mut listed_anew = finding.leaving().is_none();
    let mut moved = listings.moved();
    let mut wait = timings.initial_recovery_backoff;
    loop {
        moved.borrow_and_update();
        let Some(machine) = listings.machine(remote).filter(Machine::answers) else {
            finding.begin_again();
            until_moved(&mut moved).await;
            continue;
        };
        if !listed_anew && machine.answered.reads() {
            match listings.list_workspaces(&machine).await {
                Err(error) if !acts::refused(&error) => {
                    until_moved_or(&mut moved, &mut wait, timings).await;
                }
                _ => listed_anew = true,
            }
            continue;
        }
        let last_chosen = landings.last_chosen_on(remote);
        let workspace = match finding.find_on(&known(&machine.answered, last_chosen.as_ref())) {
            Found::NotYet => {
                until_moved(&mut moved).await;
                continue;
            }
            Found::Nothing => return None,
            Found::Workspace(workspace) => workspace,
        };
        if !machine.answered.allows(PeerCapability::FilesystemRead) {
            return Some(place_in(&workspace, &machine));
        }
        finding.asking_about(&workspace.id);
        let answer = machine
            .commands
            .resolve_workspace(ResolveWorkspaceRequest {
                checkout_id: None,
                remembered_execution_directory: None,
                workspace_id: None,
                base: None,
                path: workspace.path,
            })
            .await;
        let answer = match answer {
            Ok(resolved) => Ok(resolved),
            Err(error) if acts::refused(&error) => Err(error.to_string()),
            Err(_) => {
                until_moved_or(&mut moved, &mut wait, timings).await;
                continue;
            }
        };
        if let Some(Ok(resolved)) = finding.answer(answer) {
            return Some(place_in(&resolved.workspace, &machine));
        }
    }
}

/// `workspace` of `machine`, as a Landing stands in it.
fn place_in(workspace: &Workspace, machine: &Machine) -> LandingPlace {
    LandingPlace {
        id: workspace.id.clone(),
        path: workspace.path.clone(),
        name: machine.answered.paths.workspace_name(workspace),
    }
}

/// What `answered` says of a Remote, as the rule asks it.
fn known<'a>(answered: &'a Answered, last_chosen: Option<&'a LandingPlace>) -> KnownMachine<'a> {
    KnownMachine {
        reads: answered.reads(),
        browses: answered.allows(PeerCapability::FilesystemRead),
        listed: answered.workspaces.as_deref(),
        last_chosen: last_chosen.map(|chosen| LastChosen {
            id: &chosen.id,
            path: &chosen.path,
        }),
        worked_in: answered.sessions.as_ref().map(|sessions| {
            let mut sessions = sessions.iter().collect::<Vec<_>>();
            sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at()));
            distinct_workspaces(sessions.into_iter().filter_map(SessionListItem::workspace))
        }),
        paths: answered.paths_heard.then_some(&answered.paths),
    }
}

async fn until_moved(moved: &mut watch::Receiver<u64>) {
    if moved.changed().await.is_err() {
        // The core is going, and this with it.
        std::future::pending::<()>().await;
    }
}

/// Waits until what a Remote answered changes, or for `wait`, longer each
/// time, as nothing need change for what no way carried to be asked again.
async fn until_moved_or(
    moved: &mut watch::Receiver<u64>,
    wait: &mut Duration,
    timings: SessionCommandTimings,
) {
    tokio::select! {
        () = until_moved(moved) => {}
        () = tokio::time::sleep(*wait) => {}
    }
    *wait = (*wait * 2).min(timings.max_recovery_backoff);
}
