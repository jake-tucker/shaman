//! The Serving routes that decide for a Client what `/serve` would do: making
//! the Server ready to issue an Invite, and issuing one by the kinds of way it is
//! to offer, so no surface keeps a rule of its own for what is turned on or
//! ticked. They are server administration, refused to Peers, and no Sidekick
//! Tool offers them (ADR-0043).

use std::sync::atomic::{AtomicU64, Ordering};

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};

use super::{
    AppState, SettingChanged, decode_session_command, is_authenticated,
    operations::ServingNotAdopted, session_error_response, settings_mutation_response,
};
use crate::{
    pairing::relay::relay_address,
    protocol::{
        EnableWslServingRequest, EnableWslServingResponse, InviteOfferAnswer, InviteRelays,
        IssueInviteRequest, LOCAL_CONNECTIVITY_CHANGED_EVENT, LOCAL_CONNECTIVITY_HEARTBEAT_EVENT,
        LOCAL_CONNECTIVITY_SNAPSHOT_EVENT, ListenerState, LocalConnectivityHeartbeat,
        LocalConnectivitySnapshot, OfferInviteRequest, OfferedInvite, Relay, RelayState,
        ServingChange, ServingPreparation, ServingSettings, ServingStanding, SessionErrorCode,
        SettingMutation, SettingsSnapshot, Way, WayLeftOut,
    },
    relay_said::RelayWithheld,
    relays::failure_status,
};

static NEXT_CONNECTIVITY_REVISION: AtomicU64 = AtomicU64::new(1);

pub(super) fn routes() -> crate::route_table::Routes<AppState> {
    crate::route_table::Routes::new()
        .get("/v1/pairing/serving", serving_standing)
        .get("/v1/pairing/connectivity", remote_connectivity)
        .get(
            "/v1/pairing/connectivity/snapshot",
            local_connectivity_snapshot,
        )
        .get("/v1/pairing/connectivity/events", local_connectivity_events)
        .post("/v1/pairing/serving", prepare_serving)
        .post("/v1/pairing/serving/wsl", enable_wsl_serving)
        .post("/v1/pairing/invites/offered", offer_invite)
}

async fn serving_standing(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let serving = state.settings.borrow().settings.serving.clone();
    Json(ServingStanding {
        enabled: serving.enabled,
        listener: state.serving.listener().borrow().clone(),
        hostnames: serving.hostnames,
        discovery: serving.discovery,
        opens_network_listener: serving.listener
            && ListenerState::Open {
                address: std::net::SocketAddr::new(serving.bind_address, serving.port.max(1)),
            }
            .reachable_by_others(),
        udp_listener: state.serving.udp_bind_status(),
        forwarding_warnings: state.serving.protocol_forwarding_warnings(),
        local_discovery: state.serving.redeemer().local_discovery_snapshot(),
    })
    .into_response()
}

/// Passive local read of per-remote connectivity details, active/overlapping
/// paths, attempts, check age, and bounded redacted history (ADR-0124, #1190).
/// Strictly local administration: never initiates network probes.
async fn remote_connectivity(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(state.serving.redeemer().all_connectivity_snapshots()).into_response()
}

fn assemble_local_connectivity_snapshot(
    state: &AppState,
    revision: u64,
) -> LocalConnectivitySnapshot {
    let sampled_at_ms = state
        .local_connectivity_started_at
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX))
        .max(1) as u64;
    let mut connections_with_sockets = state
        .serving
        .redeemer()
        .live_outgoing_connections_with_sockets();
    connections_with_sockets.extend(state.serving.live_incoming_connections_with_sockets());
    let (tailscale_status, tailscale_sample_age_ms) = state
        .tailscale
        .correlate_connections(&mut connections_with_sockets);
    let mut connections: Vec<_> = connections_with_sockets
        .into_iter()
        .map(|entry| entry.record)
        .collect();
    for conn in &mut connections {
        if let Some(primary) = &mut conn.primary
            && let Some(counters) = &mut primary.traffic_counters
        {
            counters.sampled_at_ms = sampled_at_ms;
        }
    }
    connections.sort_by(|a, b| a.connection_id.cmp(&b.connection_id));
    let remotes = state.serving.redeemer().all_connectivity_snapshots();
    let incoming_history = state.serving.incoming_peer_history_snapshots();
    LocalConnectivitySnapshot {
        server_epoch: state.local_connectivity_epoch,
        revision,
        connections,
        remotes,
        incoming_history,
        tailscale_status,
        tailscale_sample_age_ms,
        tailscale_sample_ttl_ms: Some(state.tailscale.ttl_ms()),
    }
}

/// Reuses the shared revision for unchanged structural `(out_seq, in_seq, ts_seq)`
/// while ALWAYS rebuilding live connection ages and backup readiness from
/// current transport timestamps so real responses, body frames, and backup
/// revalidations since the last structural change are never hidden (`#1280`).
fn shared_local_connectivity_snapshot(
    state: &AppState,
    seq_triple: (u64, u64, u64),
) -> LocalConnectivitySnapshot {
    let revision = {
        let mut cache = state
            .local_connectivity_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.as_ref()
            && entry.seq_triple == seq_triple
        {
            entry.revision
        } else {
            let next = NEXT_CONNECTIVITY_REVISION.fetch_add(1, Ordering::AcqRel);
            state
                .local_connectivity_latest_revision
                .fetch_max(next, Ordering::AcqRel);
            *cache = Some(super::CachedConnectivityRevision {
                seq_triple,
                revision: next,
            });
            next
        }
    };
    assemble_local_connectivity_snapshot(state, revision)
}

struct ConnectivityEventStreamState {
    initial: Option<LocalConnectivitySnapshot>,
    last_revision: u64,
    last_out: u64,
    last_in: u64,
    last_ts: u64,
    heartbeat: tokio::time::Interval,
    state: AppState,
    outgoing_changes: tokio::sync::watch::Receiver<u64>,
    incoming_changes: tokio::sync::watch::Receiver<u64>,
    tailscale_changes: tokio::sync::watch::Receiver<u64>,
    shutdown: tokio::sync::watch::Receiver<Option<super::ServerShutdown>>,
}

/// Coherent passive local snapshot of all live authenticated connections
/// (outbound and inbound, idle and draining) and per-remote connectivity
/// details (`#1278`). Strictly loopback administration.
async fn local_connectivity_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let out_seq = *state.serving.redeemer().connectivity_changes().borrow();
    let in_seq = *state.serving.incoming_connectivity_changes().borrow();
    let ts_seq = *state.tailscale.subscribe().borrow();
    Json(shared_local_connectivity_snapshot(
        &state,
        (out_seq, in_seq, ts_seq),
    ))
    .into_response()
}

/// Authenticated loopback SSE stream publishing an initial coherent
/// [`LocalConnectivitySnapshot`] followed by revisioned updates whenever any
/// outgoing or incoming connection establishes, changes path, drains,
/// binds/unbinds a subscription, invalidates on wake/roam, or closes, or when
/// passive Tailscale status standing changes, plus a local delivery heartbeat
/// every 10 s (`#1278`, `#1280`, `#1288`).
///
/// Uses bounded coalescing (`watch`) so slow viewers coalesce safely to the
/// latest coherent snapshot (resnapshotting when multiple updates coalesce)
/// without blocking transport progress. Strictly passive.
async fn local_connectivity_events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authenticated(&headers, &state.descriptor.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(shutdown) = state.shutdown.attach_lifecycle_stream() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut outgoing_changes = state.serving.redeemer().connectivity_changes();
    let mut incoming_changes = state.serving.incoming_connectivity_changes();
    let mut tailscale_changes = state.tailscale.subscribe();
    // Mark current values seen before building the initial snapshot so changes
    // racing with snapshot assembly are not missed.
    let initial_out = *outgoing_changes.borrow_and_update();
    let initial_in = *incoming_changes.borrow_and_update();
    let initial_ts = *tailscale_changes.borrow_and_update();
    let initial = shared_local_connectivity_snapshot(&state, (initial_out, initial_in, initial_ts));
    let initial_revision = initial.revision;
    let heartbeat_interval = state
        .timings
        .local_connectivity_heartbeat_interval
        .max(std::time::Duration::from_millis(1));
    let mut heartbeat = tokio::time::interval(heartbeat_interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // First tick fires immediately; consume it so the first heartbeat lands
    // after one full interval.
    heartbeat.tick().await;
    let keepalive = KeepAlive::new().interval(state.timings.sse_keepalive_interval);
    let stream_state = ConnectivityEventStreamState {
        initial: Some(initial),
        last_revision: initial_revision,
        last_out: initial_out,
        last_in: initial_in,
        last_ts: initial_ts,
        heartbeat,
        state,
        outgoing_changes,
        incoming_changes,
        tailscale_changes,
        shutdown,
    };
    let stream = futures_util::stream::unfold(stream_state, |mut s| async move {
        if let Some(snapshot) = s.initial.take()
            && let Ok(json) = serde_json::to_string(&snapshot)
        {
            let event = Event::default()
                .event(LOCAL_CONNECTIVITY_SNAPSHOT_EVENT)
                .data(json);
            return Some((Ok::<Event, std::convert::Infallible>(event), s));
        }
        loop {
            let connectivity_changed = async {
                tokio::select! {
                    r = s.outgoing_changes.changed() => r,
                    r = s.incoming_changes.changed() => r,
                    r = s.tailscale_changes.changed() => r,
                }
            };
            tokio::select! {
                biased;
                changed = s.shutdown.changed() => {
                    if changed.is_err() || s.shutdown.borrow().is_some() {
                        return None;
                    }
                }
                changed = connectivity_changed => {
                    if changed.is_err() {
                        return None;
                    }
                    let cur_out = *s.outgoing_changes.borrow_and_update();
                    let cur_in = *s.incoming_changes.borrow_and_update();
                    let cur_ts = *s.tailscale_changes.borrow_and_update();
                    let coalesced = cur_out
                        .wrapping_sub(s.last_out)
                        .saturating_add(cur_in.wrapping_sub(s.last_in))
                        .saturating_add(cur_ts.wrapping_sub(s.last_ts))
                        > 1;
                    s.last_out = cur_out;
                    s.last_in = cur_in;
                    s.last_ts = cur_ts;
                    let snapshot = shared_local_connectivity_snapshot(
                        &s.state,
                        (cur_out, cur_in, cur_ts),
                    );
                    s.last_revision = snapshot.revision;
                    if let Ok(json) = serde_json::to_string(&snapshot) {
                        let event_name = if coalesced {
                            LOCAL_CONNECTIVITY_SNAPSHOT_EVENT
                        } else {
                            LOCAL_CONNECTIVITY_CHANGED_EVENT
                        };
                        let event = Event::default().event(event_name).data(json);
                        return Some((Ok(event), s));
                    }
                }
                _ = s.heartbeat.tick() => {
                    // Emit the Server's latest published revision so a viewer that
                    // missed a revision detects the forward gap immediately (#1280).
                    let latest = s
                        .state
                        .local_connectivity_latest_revision
                        .load(Ordering::Acquire)
                        .max(s.last_revision);
                    let payload = LocalConnectivityHeartbeat { revision: latest };
                    if let Ok(json) = serde_json::to_string(&payload) {
                        let event = Event::default()
                            .event(LOCAL_CONNECTIVITY_HEARTBEAT_EVENT)
                            .data(json);
                        return Some((Ok(event), s));
                    }
                }
            }
        }
    });
    Sse::new(stream).keep_alive(keepalive).into_response()
}

/// What turning Serving on did, what that left in force, and why its listener
/// could not follow, where it could not.
struct Prepared {
    change: Option<ServingChange>,
    settings: Option<SettingsSnapshot>,
    not_adopted: Option<ServingNotAdopted>,
}

/// Turns Serving on where it is off. Serving whose listener failed — Serving
/// itself could not start, say, its identity key's store not answering — is
/// asked for again, as one off is turned on: the Server tries once more, and says
/// why where it still cannot. What is in force decides, and what a Config
/// Document says only once it is in force (ADR-0067). It is a change of the
/// Setting, written to the document as the settings panel writes it.
#[allow(clippy::result_large_err)]
async fn turn_serving_on(
    state: &AppState,
    review: Option<crate::protocol::ServingReview>,
) -> Result<Prepared, Response> {
    // Carry the serialized decision back with the adoption result. A later
    // settings change may already be in force when this request resumes.
    let (decision, decided) = tokio::sync::oneshot::channel();
    let relays = state.relays.clone();
    let controller = state.serving.clone();
    let identity = state.identity.standing();
    let changed = state
        .operations
        .change_settings_as(move |current| {
            let settings = &current.settings.serving;
            let standing = identity.borrow();
            if review.is_some()
                && let Some(problem) = standing.saved_key_problem()
            {
                let _ = decision.send(Err(problem));
                return Ok(vec![]);
            }
            if let Some(review) = review
                && (!matches!(
                    standing.record,
                    Some(crate::protocol::LocalIdentityRecordState::Present { .. })
                ) || review
                    != crate::protocol::ServingReview::new(
                        settings,
                        &relays.list(),
                        standing.record.as_ref(),
                    ))
            {
                return Err(crate::settings::SettingsMutationError::Refused {
                    key: "serving.enabled".into(),
                    reason: "serving or identity changed. Review remote access and try again"
                        .into(),
                });
            }
            let failed = matches!(
                *controller.listener().borrow(),
                ListenerState::Failed { .. }
            );
            let wsl_failed = matches!(
                *controller.wsl_listener().borrow(),
                crate::serving::WslListenerState::Failed { .. }
            );
            let change = if !settings.enabled {
                Some(ServingChange::TurnedOn)
            } else if failed {
                Some(ServingChange::Recovered)
            } else {
                None
            };
            let _ = decision.send(Ok(change));
            if settings.enabled && !failed && !wsl_failed && controller.is_serving() {
                return Ok(vec![]);
            }
            Ok(vec![SettingMutation::ServingEnabled { value: Some(true) }])
        })
        .await
        .map_err(|error| settings_mutation_response(&error))?;
    let change = decided
        .await
        .expect("settings decision completed")
        .map_err(|problem| {
            super::error_response(
                StatusCode::CONFLICT,
                crate::protocol::SessionError {
                    identity_problem: Some(
                        state.identity.for_own_clients(Box::new(problem.clone())),
                    ),
                    ..crate::protocol::SessionError::new(
                        SessionErrorCode::ServingListenerFailed,
                        problem.cause,
                    )
                },
            )
        })?;
    let Some(SettingChanged { snapshot, serving }) = changed else {
        return Ok(Prepared {
            change: None,
            settings: None,
            not_adopted: None,
        });
    };
    Ok(Prepared {
        change: match &serving {
            Some(failure) if !failure.running => Some(ServingChange::CouldNotStart),
            Some(_) if change == Some(ServingChange::Recovered) => None,
            _ => change,
        },
        settings: Some(snapshot),
        not_adopted: serving,
    })
}

async fn prepare_serving(State(state): State<AppState>, request: Request) -> Response {
    let review = match decode_session_command::<Option<crate::protocol::ServingReview>>(
        &state,
        request,
        "Serving preparation",
    )
    .await
    {
        Ok(review) => review,
        Err(response) => return response,
    };
    let prepared = match turn_serving_on(&state, review).await {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };
    state.wsl.notify_watcher();
    if let Some(not_adopted) = prepared.not_adopted {
        return serving_not_adopted_response(&state, not_adopted);
    }
    let wsl_way = state.serving.wsl_way();
    let listener_open = matches!(
        *state.serving.listener().borrow(),
        ListenerState::Open { .. }
    );
    if listener_open {
        let _ = state.serving.refresh_direct_addresses().await;
    }
    let (addresses, addresses_unavailable) = match state.serving.offered_direct_ways() {
        Ok(addresses) => (addresses, None),
        Err(error) => (
            Vec::new(),
            Some(format!("could not find this machine's addresses: {error}")),
        ),
    };
    Json(ServingPreparation {
        change: prepared.change,
        settings: prepared.settings,
        addresses,
        wsl_way,
        addresses_unavailable,
    })
    .into_response()
}

/// Enables host-only WSL serving in channel-local `data_dir` state and turns
/// Serving on where it is off (ADR-0103). When `request.host_only` is set and
/// Serving was off, disables `serving.listener` before turning `serving.enabled`
/// on so no TCP/LAN socket is ever opened, leaving `serving.relays` untouched.
async fn enable_wsl_serving(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<EnableWslServingRequest>(
        &state,
        request,
        "WSL serving enable",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let env_distro = std::env::var("WSL_DISTRO_NAME")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let requested_distro = request
        .distro
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let scope = if let Some(distro) = requested_distro.as_deref() {
        crate::serving::WslPortScope::WslDistro {
            distro,
            channel: &state.channel,
        }
    } else if cfg!(windows) {
        crate::serving::WslPortScope::WindowsHost {
            channel: &state.channel,
        }
    } else if let Some(distro) = env_distro.as_deref() {
        crate::serving::WslPortScope::WslDistro {
            distro,
            channel: &state.channel,
        }
    } else {
        return session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            "WSL distro name is required to allocate a WSL2 vsock port".to_owned(),
        );
    };

    let current_serving = state.settings.borrow().settings.serving.clone();
    // Pin `serving.listener = false` BEFORE turning `serving.enabled = true`
    // (or starting Serving after a prior failed start / identity reset) so
    // host-only WSL setup never binds a LAN TCP port, while preserving an
    // already-active LAN listener if the user intentionally had Serving running.
    if request.host_only
        && !state.serving.is_serving()
        && current_serving.listener
        && let Err(error) = state
            .operations
            .change_setting(SettingMutation::ServingListener { value: Some(false) })
            .await
    {
        return settings_mutation_response(&error);
    }

    let port = match state.serving.enable_wsl_serving(scope).await {
        Ok(port) => port,
        Err(error) => return listener_failed(format!("could not enable WSL serving: {error:#}")),
    };
    state.wsl.notify_watcher();

    let prepared = match turn_serving_on(&state, None).await {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };
    state.wsl.notify_watcher();
    if let Some(not_adopted) = prepared.not_adopted {
        return serving_not_adopted_response(&state, not_adopted);
    }
    if let crate::serving::WslListenerState::Failed { reason, .. } =
        state.serving.wsl_listener().borrow().clone()
    {
        return listener_failed(reason);
    }
    Json(EnableWslServingResponse {
        port,
        wsl_way: state.serving.wsl_way(),
    })
    .into_response()
}

/// Serving that could not start for want of the identity key says why in kind,
/// as every other use of the key does.
fn serving_not_adopted_response(state: &AppState, not_adopted: ServingNotAdopted) -> Response {
    super::error_response(
        StatusCode::CONFLICT,
        crate::protocol::SessionError {
            identity_problem: not_adopted
                .identity_problem()
                .map(|problem| state.identity.for_own_clients(Box::new(problem))),
            ..crate::protocol::SessionError::new(
                SessionErrorCode::ServingListenerFailed,
                not_adopted.detail(),
            )
        },
    )
}

fn listener_failed(detail: String) -> Response {
    session_error_response(
        StatusCode::CONFLICT,
        SessionErrorCode::ServingListenerFailed,
        detail,
    )
}

/// The Relays an Invite is to offer as its asker said, and what is worth saying
/// of those it leaves out or that may not answer.
#[derive(Default)]
struct ChosenRelays {
    ways: Vec<Way>,
    /// Why each Relay it could have offered it does not.
    left_out: Vec<WayLeftOut>,
    /// Those it does offer that are not answering now.
    not_answering: Vec<Relay>,
}

/// Why an Invite cannot offer `relay`, withheld as `withheld` says.
fn way_withheld(relay: &Relay, withheld: RelayWithheld) -> WayLeftOut {
    match withheld {
        RelayWithheld::AddressUnusable => WayLeftOut::RelayAddressUnusable {
            address: relay.address.clone(),
        },
        RelayWithheld::LoginNeeded => WayLeftOut::RelayLoginNeeded {
            relay: Box::new(relay.clone()),
        },
        RelayWithheld::NotServedThrough => WayLeftOut::RelayNotServedThrough {
            address: relay.address.clone(),
        },
    }
}

/// The Relays `asked` names among those the Server holds, by the rule every
/// surface offers one by. A Relay asked for by name that cannot be offered fails
/// the whole, saying why of each, where one asked for by kind is left out and
/// said so. An address no Relay could be at fails as a bad address.
#[allow(clippy::result_large_err)]
fn chosen_relays(asked: &InviteRelays, held: &[Relay]) -> Result<ChosenRelays, Response> {
    let mut chosen = ChosenRelays::default();
    let offer = |relay: &Relay, chosen: &mut ChosenRelays| {
        chosen.ways.push(Way::Relay(relay.address.clone()));
        if relay.state == RelayState::Unreachable {
            chosen.not_answering.push(relay.clone());
        }
    };
    match asked {
        InviteRelays::None => {}
        InviteRelays::Every => {
            for relay in held {
                match RelayWithheld::of(relay) {
                    None => offer(relay, &mut chosen),
                    Some(withheld) => chosen.left_out.push(way_withheld(relay, withheld)),
                }
            }
            if held.is_empty() {
                chosen.left_out.push(WayLeftOut::NoRelayHeld);
            }
        }
        InviteRelays::Only(addresses) => {
            let mut refusals = Vec::new();
            for asked in addresses {
                let address = relay_address(asked).map_err(|failure| {
                    session_error_response(failure_status(&failure), failure.code, failure.message)
                })?;
                if chosen.ways.contains(&Way::Relay(address.clone())) {
                    continue;
                }
                match held.iter().find(|relay| relay.address == address) {
                    None => refusals.push(WayLeftOut::NoRelayAt {
                        address,
                        held: held.iter().map(|relay| relay.address.clone()).collect(),
                    }),
                    Some(relay) => match RelayWithheld::of(relay) {
                        None => offer(relay, &mut chosen),
                        Some(withheld) => refusals.push(way_withheld(relay, withheld)),
                    },
                }
            }
            if !refusals.is_empty() {
                return Err(answer(InviteOfferAnswer::RelayWithheld { why: refusals }));
            }
        }
    }
    Ok(chosen)
}

fn answer(answer: InviteOfferAnswer) -> Response {
    Json(answer).into_response()
}

/// Why this machine's addresses cannot be offered, whatever becomes of Serving,
/// as its Settings say: the listener off, or bound where no other machine could
/// reach it. Never polls OS network interfaces while the listener is closed;
/// where only opening the listener can tell (wildcard bind), returns `None`.
fn addresses_cannot_be_offered(state: &AppState, settings: &ServingSettings) -> Option<WayLeftOut> {
    if !settings.listener {
        return Some(WayLeftOut::ListenerOff);
    }
    let at = settings.bind_address.to_canonical();
    if at.is_unspecified() {
        return None;
    }
    let policy = state.serving.offered_direct_address_policy();
    match policy.normalize_ip(at) {
        Ok(_) => None,
        Err(crate::pairing::DirectAddressRejection::Loopback) => {
            Some(WayLeftOut::ListenerLoopback { at })
        }
        Err(_) => Some(WayLeftOut::NoAddress),
    }
}

/// Why no address is offered of a listener bound at `bound`, there being none.
fn no_address_at(bound: std::net::IpAddr) -> WayLeftOut {
    let at = bound.to_canonical();
    if at.is_loopback() {
        WayLeftOut::ListenerLoopback { at }
    } else {
        WayLeftOut::NoAddress
    }
}

/// This machine's addresses an Invite offers now, or why it offers none, the
/// listener standing as `listener` says. Refreshes live direct addresses when
/// the listener is open and performs zero polling while closed.
async fn addresses_offered(
    state: &AppState,
    listener: &ListenerState,
    not_adopted: Option<&ServingNotAdopted>,
) -> Result<Vec<Way>, WayLeftOut> {
    match listener {
        ListenerState::Open { address } => {
            let _ = state.serving.refresh_direct_addresses().await;
            match state.serving.offered_direct_ways() {
                Ok(addresses) if addresses.is_empty() => Err(no_address_at(address.ip())),
                Ok(addresses) => Ok(addresses),
                Err(error) => Err(WayLeftOut::AddressesUnknown {
                    reason: error.to_string(),
                }),
            }
        }
        ListenerState::Failed { reason } => Err(WayLeftOut::ListenerNotListening {
            reason: reason.clone(),
        }),
        ListenerState::Off => Err(match not_adopted {
            Some(not_adopted) => WayLeftOut::ListenerNotListening {
                reason: not_adopted.detail(),
            },
            None => WayLeftOut::ListenerOff,
        }),
    }
}

/// Issues the Invite `/serve` would have ticked, with what its asker left out
/// left out. What can be told to fail beforehand fails before Serving is turned
/// on, so asking for what cannot be offered opens nothing; what comes to fail
/// after says what it did to Serving, as it stands.
async fn offer_invite(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<OfferInviteRequest>(
        &state,
        request,
        "Invite issuance",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    let held = state.relays.list().relays;
    let chosen = match chosen_relays(&request.relays, &held) {
        Ok(chosen) => chosen,
        Err(response) => return response,
    };
    let wsl_enabled = state.serving.wsl_serving_enabled();
    let settings = state.settings.borrow().settings.serving.clone();
    let any_relay_serving =
        !settings.relays.is_empty() || held.iter().any(|relay| relay.serve_through);
    let wsl_only_enabled = wsl_enabled && !settings.listener && !any_relay_serving;
    let include_wsl = match request.wsl {
        Some(true) => true,
        Some(false) => false,
        None => wsl_only_enabled,
    };
    let wsl_can_offer = wsl_enabled && include_wsl;
    let has_direct_extras = !request.hostnames.is_empty() || !request.manual_addresses.is_empty();
    let has_configured_hostnames = request.addresses && !settings.hostnames.is_empty();
    if has_direct_extras && !settings.listener {
        return answer(InviteOfferAnswer::Failed {
            serving: None,
            message: "the serving listener is off, so an invite offers no direct hostnames or \
                      manual addresses; offer the relays it serves through, or turn the listener \
                      on"
            .to_owned(),
            identity_problem: None,
        });
    }
    if chosen.ways.is_empty() && !wsl_can_offer && !has_direct_extras {
        let addresses = request.addresses.then(|| {
            if has_configured_hostnames && settings.listener {
                None
            } else {
                addresses_cannot_be_offered(&state, &settings)
            }
        });
        if let None | Some(Some(_)) = addresses {
            let mut why: Vec<WayLeftOut> = addresses
                .flatten()
                .into_iter()
                .chain(chosen.left_out)
                .collect();
            if request.wsl == Some(true) && !wsl_enabled {
                why.push(WayLeftOut::WslOff);
            }
            return answer(InviteOfferAnswer::NothingToOffer { serving: None, why });
        }
    }
    let prepared = match turn_serving_on(&state, None).await {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };
    state.wsl.notify_watcher();
    let settings = state.settings.borrow().settings.serving.clone();
    let listener = state.serving.listener().borrow().clone();
    let wsl_listener = state.serving.wsl_listener().borrow().clone();
    let mut left_out = Vec::new();
    let mut ways = Vec::new();
    let listener_open = matches!(listener, ListenerState::Open { .. });
    let configured_hostnames = if request.addresses && listener_open {
        settings.hostnames.clone()
    } else {
        Vec::new()
    };
    if request.addresses {
        match addresses_offered(&state, &listener, prepared.not_adopted.as_ref()).await {
            Ok(addresses) => ways = addresses,
            Err(why) => {
                // Only quiet `NoAddress` / `ListenerLoopback` when configured
                // hostnames provide the direct way; always surface overflow
                // (> 64 IPs), interface scan failures (`AddressesUnknown`), and
                // listener failures so they are never silently omitted.
                let quiet_for_hostnames = !configured_hostnames.is_empty()
                    && matches!(
                        why,
                        WayLeftOut::NoAddress | WayLeftOut::ListenerLoopback { .. }
                    );
                if !quiet_for_hostnames {
                    left_out.push(why);
                }
            }
        }
    }
    // Include `Way::Wsl` when explicitly asked (`--wsl`), or automatically
    // when WSL serving is the Server's only enabled way (LAN listener disabled
    // and no Relays enabled for Serving); otherwise keep it opt-in so external
    // Invites stay clean when LAN or Relay ways are enabled.
    let any_relay_serving =
        !settings.relays.is_empty() || held.iter().any(|relay| relay.serve_through);
    let wsl_only_enabled = wsl_enabled && !settings.listener && !any_relay_serving;
    let include_wsl = match request.wsl {
        Some(true) => true,
        Some(false) => false,
        None => wsl_only_enabled,
    };
    if include_wsl {
        match wsl_listener {
            crate::serving::WslListenerState::Open { port, .. } => {
                ways.push(Way::Wsl { port });
                // When WSL serving is the only enabled way and the user did
                // not ask for addresses/relays specifically, don't report
                // ListenerOff / NoRelayHeld as failures if WSL succeeds.
                if request.wsl.is_none() && wsl_only_enabled {
                    left_out.clear();
                }
            }
            crate::serving::WslListenerState::WaitingForVmId { .. } => {
                left_out.push(WayLeftOut::WslNotListening {
                    reason: "waiting for a running WSL2 VM".to_owned(),
                });
            }
            crate::serving::WslListenerState::Failed { reason, .. } => {
                left_out.push(WayLeftOut::WslNotListening { reason });
            }
            crate::serving::WslListenerState::Off => {
                left_out.push(WayLeftOut::WslOff);
            }
        }
    }
    if !(request.wsl.is_none() && wsl_only_enabled && !ways.is_empty()) {
        left_out.extend(chosen.left_out);
    }
    ways.extend(chosen.ways);
    let nothing_to_ask = ways.is_empty()
        && configured_hostnames.is_empty()
        && request.hostnames.is_empty()
        && request.manual_addresses.is_empty();
    answer(
        match state
            .serving
            .issue_invite_granting(IssueInviteRequest {
                reviewed_invite: None,
                reviewed_network: None,
                ways,
                configured_hostnames,
                invite_only_hostnames: request.hostnames,
                manual_addresses: request.manual_addresses,
                grant: request.grant,
                network_sharing_reviewed: false,
                network_sharing: None,
                network_sharing_explicit: false,
                network_read_explicit: false,
            })
            .await
        {
            Ok((issued, grant)) => InviteOfferAnswer::Issued(Box::new(OfferedInvite {
                issued,
                grant,
                serving: prepared.change,
                left_out,
                not_answering: chosen.not_answering,
                expires_in_seconds: state.serving.invite_ttl().as_secs(),
            })),
            // Nothing asked of Serving itself failed, so the reason is that there
            // was nothing to ask for.
            Err(failure)
                if nothing_to_ask && failure.code == SessionErrorCode::InvalidInviteWays =>
            {
                InviteOfferAnswer::NothingToOffer {
                    serving: prepared.change,
                    why: left_out,
                }
            }
            Err(failure) => InviteOfferAnswer::Failed {
                serving: prepared.change,
                message: failure.message,
                identity_problem: failure
                    .identity_problem
                    .map(|problem| state.identity.for_own_clients(problem)),
            },
        },
    )
}
