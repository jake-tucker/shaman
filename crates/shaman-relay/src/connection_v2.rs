//! `unstable-2` Server connection handler (ADR-0115, ADR-0117, Spec #1130).
//!
//! Staged behind `ProtocolMode::Unstable2` until cutover (#1146):
//! - Exact `unstable-2` protocol version only (no fallback to `unstable-1`).
//! - Validates the canonical tagged `Hello` identity (`0x01 || strategy || DER SPKI`)
//!   and matches its recomputed full 32-byte BLAKE3-256 fingerprint against the
//!   opening `Shaman-Server-Fingerprint` header before issuing a fresh 32-byte
//!   connection nonce.
//! - Verifies the exact transcript proof under the Relay's bounded post-upgrade
//!   verifier (no unbounded wait queue) before any authenticated lookup or action.
//! - Routes joins, listings, waiting state, idle caps, and removals by full
//!   32-byte fingerprint pins.

use std::{
    future::Future,
    net::IpAddr,
    sync::{Arc, atomic::Ordering},
};

use axum::extract::ws::WebSocket;
use shaman_relay_protocol::{
    self as protocol, Bytes, Refusal,
    v2::{self, CanonicalIdentity, Fingerprint, RelayMessage, ServerMessage},
};

use crate::{
    admission::{self, Verdict, Verdicts},
    caps::{IdlePlace, LoginPlace, VerificationBusy},
    connection::{
        Accepted, Channel, Ended, Handover, Relay, Reserved, STOPPED_STANDING_V2, carry, cut,
        fresh_nonce, joins_capped_v2, label, login_needed_v2, login_refused_v2, logins_capped_v2,
        mismatch_v2, not_admitted_v2, refused_v2,
    },
    joiner::{Asking, NotAsked, Waiting},
    listing::{self, LOGINS_READ_AT_ONCE},
    standing::{Cut, Held},
    store::Recorded,
};

/// Converses with an `unstable-2` Server whose connection comes from `address`
/// and named `named` in its opening `Shaman-Server-Fingerprint` header.
pub(crate) async fn converse(
    socket: WebSocket,
    relay: Arc<Relay>,
    address: IpAddr,
    named: Option<String>,
) {
    let mut channel = Channel::new(socket, relay.send_timeout, relay.keepalive, address);
    let mut stopping = relay.stopping.clone();
    tokio::select! {
        _ = stopping.wait_for(|stopping| *stopping) => {}
        () = async move {
            match serve(&mut channel, &relay, named.as_deref()).await {
                Ok(Some(handover)) => hand_over_v2(channel, handover).await,
                Ok(None) | Err(Ended) => {
                    channel.close(None).await;
                }
            }
        } => {}
    }
}

async fn hand_over_v2(
    channel: Channel,
    Handover {
        taker,
        parties,
        held,
    }: Handover,
) {
    if let Err(Accepted { mut channel, .. }) = taker.send(Accepted {
        channel,
        parties,
        held,
    }) {
        let _ = channel
            .send_v2(&refused_v2(
                Refusal::Unexpected,
                "the server that asked for this join has gone",
            ))
            .await;
        channel.close(None).await;
    }
}

async fn serve(
    channel: &mut Channel,
    relay: &Relay,
    named: Option<&str>,
) -> Result<Option<Handover>, Ended> {
    let (offered, raw_identity) = match greeting_v2(channel, relay).await? {
        ServerMessage::Hello { versions, identity } => (versions, identity.0),
        _ => {
            return channel
                .refuse_v2(Refusal::Unexpected, "a server begins by saying hello")
                .await;
        }
    };
    let version = match protocol::agree(&offered, &relay.versions) {
        Ok(version) if version == v2::VERSION => version,
        Ok(_) => {
            let behind = protocol::Side::Server;
            let message = mismatch_v2(&offered, &relay.versions, behind);
            return channel
                .refuse_v2(
                    Refusal::VersionNotSupported {
                        versions: relay.versions.clone(),
                        behind,
                    },
                    message,
                )
                .await;
        }
        Err(behind) => {
            let message = mismatch_v2(&offered, &relay.versions, behind);
            return channel
                .refuse_v2(
                    Refusal::VersionNotSupported {
                        versions: relay.versions.clone(),
                        behind,
                    },
                    message,
                )
                .await;
        }
    };
    let identity = match v2::decode_identity(&raw_identity) {
        Ok(identity) => identity,
        Err(err) => {
            let message = if err.is_unsupported() {
                "the server's identity is of a kind this relay does not support"
            } else {
                "the server's identity is malformed"
            };
            return channel.refuse_v2(Refusal::UnsupportedKey, message).await;
        }
    };
    let fp = v2::fingerprint(&identity);
    // The opening header routes only and must match the recomputed full
    // fingerprint of the validated Hello identity before any challenge is
    // issued (ADR-0090, ADR-0115).
    match named {
        None => {
            return channel
                .refuse_v2(
                    Refusal::Unexpected,
                    "this server did not name its identity's fingerprint as it opened the \
                     connection, as this relay needs every server to: update Shaman on this \
                     machine",
                )
                .await;
        }
        Some(header) => {
            let Ok(header_fp) = Fingerprint::from_hex(header) else {
                return channel
                    .refuse_v2(
                        Refusal::Unexpected,
                        "the fingerprint this server named as it opened the connection is not \
                         a valid full identity fingerprint",
                    )
                    .await;
            };
            if header_fp != fp {
                return channel
                    .refuse_v2(
                        Refusal::Unexpected,
                        "the fingerprint this server named as it opened the connection is not \
                         that of the identity it said hello with",
                    )
                    .await;
            }
        }
    }
    let nonce = fresh_nonce();
    channel
        .send_v2(&RelayMessage::Challenge {
            version,
            nonce: Bytes(nonce.to_vec()),
            relay: relay.public_address.clone(),
        })
        .await?;
    let signature = match greeting_v2(channel, relay).await? {
        ServerMessage::Proof { signature } => signature.0,
        _ => {
            return channel
                .refuse_v2(
                    Refusal::Unexpected,
                    "a server proves its identity before asking anything",
                )
                .await;
        }
    };
    if v2::check_signature_bounds(&identity, &signature).is_err() {
        let message = format!(
            "the proof is not a valid signature by the identity the server named over this \
             challenge for this relay, known as {}",
            relay.public_address
        );
        return channel.refuse_v2(Refusal::WrongProof, message).await;
    }
    // Verify under the bounded post-upgrade verifier before any authenticated
    // lookup or action, shedding overload without unbounded waiting. Never
    // deduplicate by signature bytes.
    match relay
        .verifier
        .verify_v2(
            version,
            relay.public_address.clone(),
            identity.clone(),
            nonce,
            signature,
            relay.greeting_timeout,
        )
        .await
    {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            let message = format!(
                "the proof is not a signature by the identity the server named over this \
                 challenge for this relay, known as {}",
                relay.public_address
            );
            return channel.refuse_v2(Refusal::WrongProof, message).await;
        }
        Err(VerificationBusy::Shed | VerificationBusy::TimedOut) => {
            return channel
                .refuse_v2(
                    Refusal::Unavailable,
                    "this relay is verifying as many identity proofs as it can right now; try \
                     again shortly",
                )
                .await;
        }
    }
    let fp_key = fp.as_bytes().to_vec();
    let (login, mut held) = {
        let standing = relay.standing.lock().await;
        match relay
            .store
            .standing_by_fingerprint(&fp, relay.fresh_since())
            .await
        {
            Ok(Some((account, _))) if standing.undecided(account) => {
                drop(standing);
                return channel
                    .refuse_v2(
                        Refusal::Unavailable,
                        "this relay could not tell, as it started, whether its rules still admit \
                         the account this server is logged in under, and refuses it until it can; \
                         try again shortly",
                    )
                    .await;
            }
            Ok(login) => {
                let login = login.filter(|(account, _)| !standing.has_lapsed(*account));
                let held = login.as_ref().map(|(account, _)| {
                    relay
                        .holdings
                        .hold(&standing, vec![fp_key.clone()], *account)
                });
                (login.map(|(_, login)| login), held)
            }
            Err(error) => {
                drop(standing);
                return unreadable_v2(channel, error).await;
            }
        }
    };
    channel.send_v2(&RelayMessage::Proven { login }).await?;
    loop {
        let stands = held.is_some();
        let asked = tokio::select! {
            asked = asked_while_idle_v2(channel, relay, &fp_key, stands) => asked?,
            why = cut(&mut held) => return cut_off_v2(channel, why).await,
        };
        match asked {
            ServerMessage::BeginLogin { hostname } => {
                log_in_v2(
                    channel,
                    relay,
                    &identity,
                    &fp_key,
                    label(&hostname),
                    &mut held,
                )
                .await?;
            }
            ServerMessage::Forget => {
                let forgotten = {
                    let standing = relay.standing.lock().await;
                    let forgotten = relay.store.forget_by_fingerprint(&fp).await;
                    relay.cut(&standing, std::slice::from_ref(&fp_key), Cut::Refused);
                    forgotten
                };
                if let Err(error) = forgotten {
                    return unreadable_v2(channel, error).await;
                }
                channel.send_v2(&RelayMessage::Forgotten).await?;
                return Ok(None);
            }
            ServerMessage::Wait => {
                let waiting = {
                    let standing = relay.standing.lock().await;
                    relay
                        .store
                        .account_of_fingerprint(&fp, relay.fresh_since())
                        .await
                        .map(|account| {
                            account
                                .filter(|account| standing.stands(*account))
                                .map(|account| {
                                    (
                                        relay.joiner.wait(fp_key.clone()),
                                        relay.holdings.hold(
                                            &standing,
                                            vec![fp_key.clone()],
                                            account,
                                        ),
                                    )
                                })
                        })
                };
                match waiting {
                    Ok(Some((waiting, held))) => return wait_v2(channel, waiting, held).await,
                    Ok(None) => channel.send_v2(&login_needed_v2()).await?,
                    Err(error) => return unreadable_v2(channel, error).await,
                }
            }
            ServerMessage::Join { server } => {
                if join_v2(channel, relay, &fp, &server).await? {
                    return Ok(None);
                }
            }
            ServerMessage::Accept { join } => match take_up_v2(relay, &join.0, &fp).await {
                Ok(Some(handover)) => return Ok(Some(handover)),
                Ok(None) => {
                    channel
                        .send_v2(&refused_v2(
                            Refusal::Unexpected,
                            "no join by that name awaits this server",
                        ))
                        .await?;
                }
                Err(error) => return unreadable_v2(channel, error).await,
            },
            ServerMessage::ListLogins => match logins_listed_v2(relay, &fp).await {
                Ok(Some(listed)) => channel.send_v2(&listed).await?,
                Ok(None) => channel.send_v2(&login_needed_v2()).await?,
                Err(error) => return unreadable_v2(channel, error).await,
            },
            ServerMessage::Hello { .. } | ServerMessage::Proof { .. } => {
                channel
                    .send_v2(&refused_v2(
                        Refusal::Unexpected,
                        "the server has already proven its identity",
                    ))
                    .await?;
            }
            ServerMessage::Unrecognized => {
                channel
                    .send_v2(&refused_v2(
                        Refusal::Unexpected,
                        "the relay does not recognize what the server asked",
                    ))
                    .await?;
            }
        }
    }
}

async fn logins_listed_v2(relay: &Relay, fp: &Fingerprint) -> anyhow::Result<Option<RelayMessage>> {
    let standing = relay.standing.lock().await;
    let Some(account) = relay
        .store
        .account_of_fingerprint(fp, relay.fresh_since())
        .await?
        .filter(|account| standing.stands(*account))
    else {
        return Ok(None);
    };
    let mut logins = relay
        .store
        .logins_under_fingerprints(account, fp, LOGINS_READ_AT_ONCE + 1)
        .await?;
    let more = logins.len() > LOGINS_READ_AT_ONCE;
    logins.truncate(LOGINS_READ_AT_ONCE);
    Ok(Some(listing::answer_v2(logins, more, |listed_fp| {
        relay.joiner.waits(listed_fp.as_bytes())
    })))
}

async fn idle_place_v2(
    channel: &mut Channel,
    relay: &Relay,
    fp_key: &[u8],
    stands: bool,
) -> Result<IdlePlace, Ended> {
    match relay.idle.take(fp_key, stands) {
        Some(place) => Ok(place),
        None => {
            let limit = relay.idle.limit(stands);
            let message = if stands {
                format!(
                    "this server holds {limit} idle connections at this relay, as many as it may; \
                     it is let have another once one ends or is put to use"
                )
            } else {
                format!(
                    "this server holds {limit} idle connections at this relay, as many as a \
                     server holding no login there may; it is let have another once one ends or \
                     is put to use"
                )
            };
            channel.refuse_v2(Refusal::Unavailable, message).await
        }
    }
}

async fn asked_while_idle_v2(
    channel: &mut Channel,
    relay: &Relay,
    fp_key: &[u8],
    stands: bool,
) -> Result<ServerMessage, Ended> {
    let let_go_at =
        (!stands).then(|| tokio::time::Instant::now() + relay.idle_timeout_without_login);
    if let Ok(asked) = tokio::time::timeout(relay.idle_grace, asked_by_v2(channel, let_go_at)).await
    {
        return asked;
    }
    let _place = idle_place_v2(channel, relay, fp_key, stands).await?;
    asked_by_v2(channel, let_go_at).await
}

async fn asked_by_v2(
    channel: &mut Channel,
    let_go_at: Option<tokio::time::Instant>,
) -> Result<ServerMessage, Ended> {
    match let_go_at {
        Some(at) => tokio::time::timeout_at(at, channel.receive_v2())
            .await
            .unwrap_or(Err(Ended)),
        None => channel.receive_v2().await,
    }
}

async fn wait_v2(
    channel: &mut Channel,
    mut waiting: Waiting<Accepted>,
    mut held: Held,
) -> Result<Option<Handover>, Ended> {
    channel.send_v2(&RelayMessage::Waiting).await?;
    loop {
        tokio::select! {
            why = held.cut() => return cut_off_v2(channel, why).await,
            reach = waiting.reaches.recv() => {
                let Some(join) = reach else {
                    return Ok(None);
                };
                channel.send_v2(&RelayMessage::Reach { join: Bytes(join) }).await?;
            }
            spoken = channel.receive_v2() => {
                spoken?;
                channel
                    .send_v2(&refused_v2(
                        Refusal::Unexpected,
                        "a waiting server asks nothing on the connection it waits on",
                    ))
                    .await?;
            }
        }
    }
}

async fn join_v2(
    channel: &mut Channel,
    relay: &Relay,
    caller_fp: &Fingerprint,
    server_fp: &Fingerprint,
) -> Result<bool, Ended> {
    let not_waiting = |message| refused_v2(Refusal::NotWaiting, message);
    let asked = {
        let standing = relay.standing.lock().await;
        match one_account_v2(relay, &standing, caller_fp, server_fp).await {
            Ok(Ok(account)) => Ok(ask_v2(relay, &standing, caller_fp, server_fp, account)),
            Ok(Err(refusal)) => Ok(Err(refusal)),
            Err(error) => Err(error),
        }
    };
    let (mut asking, reserved) = match asked {
        Ok(Ok(asked)) => asked,
        Ok(Err(refusal)) => return channel.send_v2(&refusal).await.map(|()| false),
        Err(error) => return unreadable_v2(channel, error).await,
    };
    let taken_up = tokio::select! {
        taken_up = tokio::time::timeout(relay.join_timeout, &mut asking.taken_up) => taken_up,
        spoken = channel.receive_v2() => {
            spoken?;
            drop(reserved);
            return channel
                .refuse_v2(Refusal::Unexpected, "a server waits for its join to be made")
                .await;
        }
    };
    drop(asking);
    let Accepted {
        channel: mut serving,
        parties,
        mut held,
    } = match taken_up {
        Ok(Ok(accepted)) => accepted,
        Ok(Err(_)) => {
            drop(reserved);
            let refusal = {
                let standing = relay.standing.lock().await;
                one_account_v2(relay, &standing, caller_fp, server_fp).await
            };
            let refusal = match refusal {
                Ok(Err(refusal)) => refusal,
                Ok(Ok(_)) => not_waiting("the server named did not take the join up"),
                Err(error) => return unreadable_v2(channel, error).await,
            };
            return channel.send_v2(&refusal).await.map(|()| false);
        }
        Err(_) => {
            drop(reserved);
            relay
                .workload
                .joins_timed_out
                .fetch_add(1, Ordering::AcqRel);
            return channel
                .send_v2(&not_waiting(
                    "the server named did not take the join up in time",
                ))
                .await
                .map(|()| false);
        }
    };
    if serving.send_v2(&RelayMessage::Joined).await.is_err() {
        drop(reserved);
        return channel
            .send_v2(&not_waiting("the server named went as it took the join up"))
            .await
            .map(|()| false);
    }
    let Reserved { place, room } = reserved;
    let entry = relay
        .connection_log
        .begin(room, parties, channel.address(), serving.address());
    channel.send_v2(&RelayMessage::Joined).await?;
    relay
        .workload
        .joins_succeeded
        .fetch_add(1, Ordering::AcqRel);
    let _active_join = relay.workload.begin_join();
    let cut = async {
        held.cut().await;
    };
    carry(channel, serving, relay.send_timeout, entry, cut).await;
    drop(_active_join);
    drop(place);
    Ok(true)
}

fn ask_v2(
    relay: &Relay,
    standing: &Verdicts,
    caller_fp: &Fingerprint,
    server_fp: &Fingerprint,
    account: i64,
) -> Result<(Asking<Accepted>, Reserved), RelayMessage> {
    let not_waiting = |message| refused_v2(Refusal::NotWaiting, message);
    let Some(place) = relay.joined.take(standing, account) else {
        relay
            .workload
            .joins_account_capped
            .fetch_add(1, Ordering::AcqRel);
        return Err(joins_capped_v2(relay.joined.limit()));
    };
    let Some(room) = relay.connection_log.room() else {
        return Err(refused_v2(
            Refusal::Unavailable,
            "this relay cannot record another joined connection just now, so it joins none; ask \
             again later",
        ));
    };
    let asking = relay
        .joiner
        .ask(server_fp.as_bytes(), caller_fp.as_bytes(), account)
        .map_err(|not_asked| match not_asked {
            NotAsked::NotWaiting => {
                relay
                    .workload
                    .joins_not_waiting
                    .fetch_add(1, Ordering::AcqRel);
                not_waiting("the server named is not waiting to be reached at this relay")
            }
            NotAsked::Busy => {
                relay
                    .workload
                    .joins_busy_destination
                    .fetch_add(1, Ordering::AcqRel);
                not_waiting("the server named has as many joins asked of it as it may; ask again")
            }
        })?;
    Ok((asking, Reserved { place, room }))
}

async fn one_account_v2(
    relay: &Relay,
    standing: &Verdicts,
    caller_fp: &Fingerprint,
    server_fp: &Fingerprint,
) -> anyhow::Result<Result<i64, RelayMessage>> {
    let fresh_since = relay.fresh_since();
    let stands = |account: &i64| standing.stands(*account);
    let Some(joining) = relay
        .store
        .account_of_fingerprint(caller_fp, fresh_since)
        .await?
        .filter(stands)
    else {
        return Ok(Err(login_needed_v2()));
    };
    Ok(
        match relay
            .store
            .account_of_fingerprint(server_fp, fresh_since)
            .await?
            .filter(stands)
        {
            None => Err(refused_v2(
                Refusal::UnknownServer,
                "this relay knows no server by the identity fingerprint named",
            )),
            Some(serving) if serving != joining => Err(refused_v2(
                Refusal::DifferentAccounts,
                "the server named is logged in under another account, and this relay joins only \
                 servers logged in under the same one",
            )),
            Some(account) => Ok(account),
        },
    )
}

async fn take_up_v2(
    relay: &Relay,
    name: &[u8],
    server_fp: &Fingerprint,
) -> anyhow::Result<Option<Handover>> {
    let standing = relay.standing.lock().await;
    let Some(taken_up) = relay.joiner.take_up(name, server_fp.as_bytes()) else {
        return Ok(None);
    };
    if !standing.stands(taken_up.account) {
        return Ok(None);
    }
    let Ok(asker_fp) = Fingerprint::from_slice(&taken_up.asker_key) else {
        return Ok(None);
    };
    let parties = relay
        .store
        .parties_by_fingerprint(&asker_fp, server_fp, taken_up.account, relay.fresh_since())
        .await?;
    Ok(parties.map(|parties| Handover {
        taker: taken_up.taker,
        parties,
        held: relay.holdings.hold(
            &standing,
            vec![taken_up.asker_key, server_fp.as_bytes().to_vec()],
            taken_up.account,
        ),
    }))
}

async fn log_in_v2(
    channel: &mut Channel,
    relay: &Relay,
    canonical_identity: &CanonicalIdentity,
    fp_key: &[u8],
    hostname: String,
    held: &mut Option<Held>,
) -> Result<(), Ended> {
    let Some(mut place) = relay.logins.begin(fp_key) else {
        return channel
            .send_v2(&refused_v2(
                Refusal::LoginUnavailable,
                "this relay has as many logins under way at once as it takes; log in again in a \
                 minute",
            ))
            .await;
    };
    let login = match attending_v2(channel, &mut place, relay.provider.begin_login()).await? {
        Ok(login) => login,
        Err(refusal) => {
            drop(place);
            return channel.send_v2(&login_refused_v2(refusal)).await;
        }
    };
    channel
        .send_v2(&RelayMessage::LoginStarted {
            verification_uri: login.verification_uri.clone(),
            user_code: login.user_code.clone(),
            expires_in_seconds: u64::try_from(login.expires_in.as_millis().div_ceil(1000))
                .unwrap_or(u64::MAX),
        })
        .await?;
    let outcome = attending_v2(
        channel,
        &mut place,
        tokio::time::timeout(login.expires_in, relay.provider.finish_login(&login)),
    )
    .await?
    .unwrap_or(Err(crate::identity::LoginRefusal::Expired));
    let identity = match outcome {
        Ok(identity) => identity,
        Err(refusal) => {
            drop(place);
            return channel.send_v2(&login_refused_v2(refusal)).await;
        }
    };
    let provider = relay.provider.name();
    let check = relay.checks.begin(provider, &identity.subject);
    let verdict = attending_v2(
        channel,
        &mut place,
        relay
            .admission
            .decide(provider, &identity, relay.admission_timeout),
    )
    .await?;
    drop(place);
    match verdict {
        Verdict::Admitted => {}
        Verdict::NotAdmitted => {
            return match admission::refuse(relay, &check).await {
                Ok(()) => {
                    channel
                        .send_v2(&not_admitted_v2(provider, &identity.username))
                        .await
                }
                Err(error) => unreadable_v2(channel, error).await,
            };
        }
        Verdict::Undecided(why) => {
            tracing::warn!("a login was refused, as the admission rules could not tell: {why}");
            return channel
                .send_v2(&refused_v2(
                    Refusal::LoginUnavailable,
                    "the relay could not tell just now whether it admits you; log in again later",
                ))
                .await;
        }
    }
    let username = identity.username.clone();
    let formed = {
        let mut standing = relay.standing.lock().await;
        if standing.may_admit(&check) {
            let recorded = relay
                .store
                .record_login_v2(
                    provider,
                    identity,
                    canonical_identity,
                    hostname,
                    relay.clock.now(),
                    relay.logins_per_account,
                )
                .await;
            if let Ok(Some(recorded)) = &recorded {
                standing.admitted(&check);
                standing.restored(recorded.id);
                relay.joiner.give_up_joins_of(fp_key);
                if recorded.moved() {
                    relay.cut(&standing, &[fp_key.to_vec()], Cut::Moved);
                }
                *held = Some(
                    relay
                        .holdings
                        .hold(&standing, vec![fp_key.to_vec()], recorded.id),
                );
            }
            recorded.map(|recorded| recorded.map_or(Formed::AtCap, Formed::Recorded))
        } else {
            Ok(Formed::Outranked)
        }
    };
    match formed {
        Ok(Formed::Recorded(recorded)) => {
            channel
                .send_v2(&RelayMessage::LoginDone {
                    account: recorded.account,
                })
                .await
        }
        Ok(Formed::AtCap) => {
            channel
                .send_v2(&logins_capped_v2(
                    provider,
                    &username,
                    relay.logins_per_account,
                ))
                .await
        }
        Ok(Formed::Outranked) => channel.send_v2(&not_admitted_v2(provider, &username)).await,
        Err(error) => unreadable_v2(channel, error).await,
    }
}

enum Formed {
    Recorded(Recorded),
    AtCap,
    Outranked,
}

async fn attending_v2<T>(
    channel: &mut Channel,
    place: &mut LoginPlace,
    work: impl Future<Output = T>,
) -> Result<T, Ended> {
    tokio::select! {
        done = work => Ok(done),
        spoken = channel.receive_v2() => {
            spoken?;
            channel
                .refuse_v2(Refusal::Unexpected, "a server waits for its login to end")
                .await
        }
        () = place.given_up() => {
            channel
                .refuse_v2(
                    Refusal::LoginUnavailable,
                    "this login was given up for a later login this server began, since a \
                     server logs in on one connection at a time",
                )
                .await
        }
    }
}

async fn unreadable_v2<T>(channel: &mut Channel, error: anyhow::Error) -> Result<T, Ended> {
    tracing::error!("the relay's records could not be used: {error:#}");
    channel
        .refuse_v2(
            Refusal::LoginUnavailable,
            "the relay could not use its records; its operator can see why in its log",
        )
        .await
}

async fn greeting_v2(channel: &mut Channel, relay: &Relay) -> Result<ServerMessage, Ended> {
    tokio::time::timeout(relay.greeting_timeout, channel.receive_v2())
        .await
        .unwrap_or(Err(Ended))
}

async fn cut_off_v2(channel: &mut Channel, why: Cut) -> Result<Option<Handover>, Ended> {
    match why {
        Cut::Refused => {
            channel
                .refuse_v2(Refusal::LoginNeeded, STOPPED_STANDING_V2)
                .await
        }
        Cut::Moved => Ok(None),
    }
}
