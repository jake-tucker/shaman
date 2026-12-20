//! Pairing with a Serving Server by its Invite (ADR-0077): reading the Invite
//! for the confirmation screen, dialling nothing, and confirming it, which
//! redeems it as an ordinary Peer.
//!
//! A phone holds one Remote for each Server, so an Invite from a Server it
//! already holds replaces that Pairing. It offers nothing to pair back and
//! dials no IPv6 link-local way. Confirming keeps dialling for a few seconds
//! while no way answers, so that allowing the local network prompt is
//! followed by success without a tap; nothing is kept from a pairing that
//! fails.

use std::sync::Arc;

use shaman_pairing::{DirectAddressPolicy, PairingFailure, ParsedInvite, Redemption};
use shaman_protocol::{RedeemInviteRequest, SessionErrorCode, UnreachableReason, Way};

use crate::{
    Inner,
    behind::Behind,
    relays::{self, LoginOffer, RelayHint},
};

/// What the confirmation screen shows of an Invite, read without dialling
/// anything.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum InviteReading {
    Readable {
        invite: ReadInvite,
    },
    /// The text is not an Invite this phone can read, and why.
    Unreadable {
        message: String,
    },
}

/// An Invite, as the confirmation screen shows it before anything is
/// dialled.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ReadInvite {
    /// The Serving Server's hostname, as its Invite gives it.
    pub hostname: String,
    /// The fingerprint of its identity key, whole.
    pub fingerprint: String,
    /// The ways it offers, in the order they are dialled in.
    pub ways: Vec<OfferedWay>,
    /// The name the Remote is first offered under: the one this phone holds
    /// it by already, or its hostname.
    pub remote_name: String,
    /// Said where this phone holds the Server already: under which name, and
    /// that pairing again replaces that Pairing.
    pub held: Option<String>,
    /// The name this phone goes by, as it will give itself to the Server.
    pub device_name: String,
    /// Initial local sharing choice offered on the reviewed pairing
    /// confirmation screen (`true` for a fresh ordinary pairing; preserved
    /// existing local choice when re-pairing a server this phone already
    /// holds).
    pub initial_share_connection_details: bool,
    /// Core-owned label for the pairing confirmation screen's sharing toggle.
    pub sharing_toggle_label: String,
    /// Core-owned explanation shown beside the pairing confirmation screen's
    /// network sharing control.
    ///
    /// Note: #1294 provides the phone's sharing review on the confirmation
    /// screen and clamps older servers to private on commit; #1292 will
    /// upgrade this to post-preparation actual proposed read access and both
    /// sharing choices once two-phase prepare-before-commit lands.
    pub sharing_note: String,
}

/// A way an Invite offers.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct OfferedWay {
    /// The way as it reads: a direct way's address, or a Relay's.
    pub address: String,
    /// Said of a way the phone will not dial, or not until it logs in.
    pub note: Option<String>,
    /// The offer to log in at a Relay way's Relay, where this phone's Login
    /// there needs one: pairing needs it only where no other way answers.
    pub login: Option<LoginOffer>,
}

/// What came of confirming a pairing.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PairingOutcome {
    /// The Remote is paired under `name`, and the Outlook turned toward it.
    Paired { name: String },
    /// Nothing was paired, in the Server's words where it said them, with
    /// what the phone offers next.
    Failed { message: String, again: TryInstead },
    /// The Remote's name is not one it can be held by, said beside it.
    RemoteNameRefused { message: String },
    /// The phone's name is not one the Server would keep, said beside it.
    DeviceNameRefused { message: String },
    /// No way answered, and a Relay way would once this phone logs in at
    /// its Relay, as `message` says: pairing goes on by itself once the
    /// login `login` offers is done, while the Invite lives; or it may be
    /// tried again as it is, as where a direct way failed for a moment.
    LoginNeeded {
        message: String,
        login: LoginOffer,
        try_again: String,
    },
}

/// What a failed pairing offers next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum TryInstead {
    /// The Invite is dead, spent, expired or superseded, or is not one this
    /// phone can redeem: only a new one will pair.
    ScanAgain,
    /// No way answered, or the phone could not keep what it was given: the
    /// same Invite may pair, until it dies.
    TryAgain,
}

/// What the scanner's screen, and the offer to scan where pairing begins, say:
/// the app shows whichever the camera calls for, which the core never sees.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ScanWords {
    /// Said while the scanner scans.
    pub looking: String,
    /// Said of a code the scanner passed over, not being an Invite, while it
    /// stays in sight.
    pub passed_over: String,
    /// Said where Shaman may not use the camera, beside the way to the
    /// Settings app.
    pub camera_refused: String,
    /// Said where this phone has no camera that scans, as the simulator has
    /// none.
    pub no_camera: String,
    /// Said where the camera stopped as it scanned.
    pub camera_failed: String,
}

impl ScanWords {
    pub(crate) fn new() -> Self {
        Self {
            looking: "Looking for a Shaman invite".to_owned(),
            passed_over: "That code is not a Shaman invite".to_owned(),
            camera_refused: "Shaman may not use the camera. Allow it in the Settings app to scan, \
                             or paste the invite."
                .to_owned(),
            no_camera: "This phone has no camera that can scan. Paste the invite instead."
                .to_owned(),
            camera_failed: "The camera stopped scanning. Paste the invite instead.".to_owned(),
        }
    }
}

/// What the screen where pairing begins says to do.
pub(crate) const PROMPT: &str = "On the server, run /serve in Shaman and press q to show a QR code, \
                                 or run `shaman serve invite` to copy the invite, then scan the code or \
                                 paste the invite here.";

/// Reads `text` as a version 2 Invite for the confirmation screen, dialling
/// nothing, preserving distinct older-machine vs update-app vs malformed
/// messages (ADR-0118).
pub(crate) fn read(inner: &Inner, text: &str) -> InviteReading {
    match read_categorised(inner, text) {
        CategorisedInviteReading::Readable { invite } => InviteReading::Readable { invite },
        CategorisedInviteReading::Unreadable { message, .. } => {
            InviteReading::Unreadable { message }
        }
    }
}

/// Records any Relays offered by an Invite so a login may be asked for before
/// the Server becomes a Remote, and builds the confirmation screen's
/// [`ReadInvite`].
fn build_read_invite(
    inner: &Inner,
    fingerprint: String,
    hostname: String,
    ways: &[Way],
    held: Option<(String, bool)>,
) -> ReadInvite {
    let policy = inner.timings.redeemer.direct_address_policy;
    let ways = policy.sanitize_ways(ways);
    // A login may be asked for at a Relay the Invite offers before its
    // Server is a Remote.
    *inner
        .invited_relays
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = ways
        .iter()
        .filter_map(|way| match way {
            Way::Relay(relay) => Some(relay.clone()),
            _ => None,
        })
        .collect();
    let (held_name, initial_share_connection_details) = match held {
        Some((name, local_share)) => (Some(name), local_share),
        None => (None, true),
    };
    let display_name = held_name.as_deref().unwrap_or(&hostname);
    let sharing_note = crate::network_sharing::pairing_sharing_note(display_name);
    ReadInvite {
        fingerprint,
        ways: ways
            .iter()
            .map(|way| {
                let hint = inner.relays.hint(std::slice::from_ref(way));
                OfferedWay {
                    address: way.to_string(),
                    note: match &hint {
                        Some(RelayHint::LoginNeeded { .. }) => Some("login needed".to_owned()),
                        Some(RelayHint::OtherAccount { .. }) => {
                            Some("logged in under another account".to_owned())
                        }
                        None => {
                            (!dialled(way, policy)).then(|| "not dialled from a phone".to_owned())
                        }
                    },
                    login: hint.as_ref().map(RelayHint::offer),
                }
            })
            .collect(),
        remote_name: held_name.clone().unwrap_or_else(|| hostname.clone()),
        held: held_name.map(|name| {
            format!(
                "This phone is already paired with this server as {name}. Pairing again replaces \
                 that pairing."
            )
        }),
        hostname,
        device_name: inner.device.borrow().name.clone(),
        initial_share_connection_details,
        sharing_toggle_label: shaman_client_model::paired_peers::SHARE_CONNECTION_DETAILS_LABEL
            .to_owned(),
        sharing_note,
    }
}

/// Post-preparation review details for the phone's pairing confirmation screen
/// after authenticated `Prepare` and before `Commit` (#1274, #1292). Never
/// includes the Serving Server's topology.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PreparedPairing {
    /// Server hostname reported in authenticated `Prepare`.
    pub hostname: String,
    /// Full fingerprint of the Serving Server's identity key.
    pub fingerprint: String,
    /// Actual proposed `network:read` status line (e.g. `"Network read: allowed"`).
    pub proposed_read_access: String,
    /// Serving Server's sharing choice line (e.g. `"Studio’s sharing choice: on"`).
    pub other_sharing_line: String,
    /// Core-owned label for this phone's sharing toggle.
    pub local_sharing_label: String,
    /// Core-owned disclosure explaining what is revealed and excluded.
    pub disclosure: String,
    /// Core-owned cancellation assurance (invite stays unspent, permissions unchanged).
    pub cancellation_note: String,
    /// Optional note when this phone already retains a pairing with this server.
    pub retained_note: Option<String>,
    /// Whether the Serving Server supports reviewed network sharing during pairing.
    pub supports_review: bool,
    /// Initial value for this phone's sharing toggle.
    pub initial_local_share: bool,
}

/// What came of running authenticated `Prepare` before commit on the phone.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PreparePairingOutcome {
    Prepared {
        prepared: PreparedPairing,
    },
    Failed {
        message: String,
        again: TryInstead,
    },
    LoginNeeded {
        message: String,
        login: LoginOffer,
        try_again: String,
    },
}

/// Builds a [`PreparedPairing`] using the core's own [`shaman_client_model::paired_peers::PairingPreparationReview`]
/// projection so debug fake scenarios never duplicate core prose in Swift.
#[uniffi::export]
#[allow(clippy::too_many_arguments)]
pub fn fake_prepared_pairing(
    hostname: String,
    display_name: String,
    fingerprint: String,
    supports_review: bool,
    network_read_allowed: bool,
    serving_share: Option<bool>,
    retained_identity: bool,
    initial_local_share: bool,
) -> PreparedPairing {
    let mut capabilities = vec![shaman_protocol::PeerCapability::SessionsRead];
    if network_read_allowed {
        capabilities.push(shaman_protocol::PeerCapability::NetworkRead);
    }
    let grant = shaman_protocol::PeerGrant::new(
        capabilities,
        shaman_protocol::PostureCeiling::Unrestricted,
    );
    let prepared = shaman_protocol::PreparedInvite {
        hostname: hostname.clone(),
        fingerprint: fingerprint.clone(),
        grant: shaman_protocol::StatedGrant::from(grant),
        serving_share: supports_review.then_some(serving_share).flatten(),
        supports_network_sharing_review: supports_review,
        retained_identity,
        existing_local_share: retained_identity.then_some(initial_local_share),
        initial_local_share: supports_review && initial_local_share,
    };
    let review =
        shaman_client_model::paired_peers::PairingPreparationReview::of(&prepared, &display_name);
    PreparedPairing {
        hostname,
        fingerprint,
        proposed_read_access: review.proposed_read_access,
        other_sharing_line: review.other_sharing_line,
        local_sharing_label: review.local_sharing_label.to_owned(),
        disclosure: review.disclosure.to_owned(),
        cancellation_note: review.cancellation_note.to_owned(),
        retained_note: review.retained_note,
        supports_review: review.supports_review,
        initial_local_share: review.initial_local_share,
    }
}

/// Runs authenticated `EnrollmentPhase::Prepare` for `text` without spending
/// the invite or modifying local pairing records (#1274, #1292).
pub(crate) async fn prepare(inner: &Arc<Inner>, text: &str) -> PreparePairingOutcome {
    let mut invite = match shaman_pairing::invite_v2::parse_staged_user_invite_v2(text) {
        Ok(invite) => ParsedInvite::from(invite),
        Err(error) => {
            return PreparePairingOutcome::Failed {
                message: unread_v2(&error),
                again: TryInstead::ScanAgain,
            };
        }
    };
    let policy = inner.timings.redeemer.direct_address_policy;
    invite.ways = policy
        .sanitize_ways(&invite.ways)
        .into_iter()
        .filter(|way| dialled(way, policy))
        .collect();
    invite
        .staged_ways
        .retain(|way| !matches!(way, shaman_pairing::StagedWay::Wsl { .. }));
    if invite.ways.is_empty() {
        return PreparePairingOutcome::Failed {
            message: "This invite offers no way a phone can dial.".to_owned(),
            again: TryInstead::ScanAgain,
        };
    }
    let ways = invite.ways.clone();
    let held_name = held_as(inner, &invite);
    let prepared_key = (
        invite.server_pin.to_string(),
        invite.token.enrollment_common_name().as_str().to_owned(),
    );
    match inner
        .redeemer
        .prepare_parsed_invite(invite, Vec::new())
        .await
    {
        Ok(prepared) => {
            inner.prepared_pairings.lock().unwrap().insert(
                prepared_key,
                (
                    prepared.supports_network_sharing_review,
                    prepared.serving_share,
                ),
            );
            let display_name = held_name.as_deref().unwrap_or(&prepared.hostname);
            let review = shaman_client_model::paired_peers::PairingPreparationReview::of(
                &prepared,
                display_name,
            );
            PreparePairingOutcome::Prepared {
                prepared: PreparedPairing {
                    hostname: prepared.hostname,
                    fingerprint: prepared.fingerprint,
                    proposed_read_access: review.proposed_read_access,
                    other_sharing_line: review.other_sharing_line,
                    local_sharing_label: review.local_sharing_label.to_owned(),
                    disclosure: review.disclosure.to_owned(),
                    cancellation_note: review.cancellation_note.to_owned(),
                    retained_note: review.retained_note,
                    supports_review: review.supports_review,
                    initial_local_share: review.initial_local_share,
                },
            }
        }
        Err(failure) => {
            let relay_hint = refused_at(&failure).or_else(|| inner.relays.hint(&ways));
            match relay_hint {
                Some(hint)
                    if (failure.code == SessionErrorCode::PairingConnectionFailed
                        && !failure.said_by_the_other)
                        || matches!(
                            failure.code,
                            SessionErrorCode::RelayLoginNeeded
                                | SessionErrorCode::RelayDifferentAccounts
                        ) =>
                {
                    match login_needed(&hint) {
                        PairingOutcome::LoginNeeded {
                            message,
                            login,
                            try_again,
                        } => PreparePairingOutcome::LoginNeeded {
                            message,
                            login,
                            try_again,
                        },
                        _ => PreparePairingOutcome::Failed {
                            message: failure.message,
                            again: TryInstead::TryAgain,
                        },
                    }
                }
                _ => match failed(failure) {
                    PairingOutcome::Failed { message, again } => {
                        PreparePairingOutcome::Failed { message, again }
                    }
                    _ => PreparePairingOutcome::Failed {
                        message: "Pairing preparation failed.".to_owned(),
                        again: TryInstead::TryAgain,
                    },
                },
            }
        }
    }
}

/// Confirms the pairing `text` invites to, naming the Remote `remote_name`
/// and this phone `device_name`: redeems it, replacing any Remote of the
/// same Server, keeps the phone's name and turns the Outlook of `window`,
/// which asked, toward the Remote. Nothing is kept where it fails.
pub(crate) async fn confirm(
    inner: &Arc<Inner>,
    window: &crate::window::Window,
    text: &str,
    remote_name: &str,
    device_name: &str,
    reviewed_network_sharing: Option<bool>,
) -> PairingOutcome {
    let mut invite = match shaman_pairing::invite_v2::parse_staged_user_invite_v2(text) {
        Ok(invite) => ParsedInvite::from(invite),
        Err(error) => {
            return PairingOutcome::Failed {
                message: unread_v2(&error),
                again: TryInstead::ScanAgain,
            };
        }
    };
    let device_name = match shaman_pairing::shown_peer_name(device_name) {
        Ok(name) => name,
        Err(refusal) => {
            return PairingOutcome::DeviceNameRefused {
                message: refusal.to_string(),
            };
        }
    };
    let remote_name = remote_name.trim().to_owned();
    if let Err(failure) = shaman_pairing::validate_remote_name(&remote_name) {
        return PairingOutcome::RemoteNameRefused {
            message: failure.message,
        };
    }
    if let Some(other) =
        inner.redeemer.records().into_iter().find(|stored| {
            stored.remote.name == remote_name && stored.server_pin != invite.server_pin
        })
    {
        return PairingOutcome::RemoteNameRefused {
            message: format!(
                "This phone holds another server as {}; choose another name",
                other.remote.name
            ),
        };
    }
    let policy = inner.timings.redeemer.direct_address_policy;
    invite.ways = policy
        .sanitize_ways(&invite.ways)
        .into_iter()
        .filter(|way| dialled(way, policy))
        .collect();
    invite
        .staged_ways
        .retain(|way| !matches!(way, shaman_pairing::StagedWay::Wsl { .. }));
    if invite.ways.is_empty() {
        return PairingOutcome::Failed {
            message: "This invite offers no way a phone can dial.".to_owned(),
            again: TryInstead::ScanAgain,
        };
    }

    // One pairing at a time, so two never replace one another's Remote.
    let _pairing = inner.pairing.lock().await;
    let prepared_key = (
        invite.server_pin.to_string(),
        invite.token.enrollment_common_name().as_str().to_owned(),
    );
    let prepared_state = inner
        .prepared_pairings
        .lock()
        .unwrap()
        .get(&prepared_key)
        .copied();
    let (network_sharing_reviewed, effective_sharing, acked_serving_share) =
        match (reviewed_network_sharing, prepared_state) {
            (Some(choice), Some((true, serving_share))) => (true, Some(choice), serving_share),
            // Always honour an explicit `false` (declining/withdrawing sharing)
            // even without preparation, without claiming review or activating
            // network:read (#1292).
            (Some(false), _) => (false, Some(false), None),
            _ => (false, None, None),
        };
    let replaced = held_as(inner, &invite);
    let ways = invite.ways.clone();
    let remote = match keep_dialling(
        inner,
        invite,
        &remote_name,
        &device_name,
        effective_sharing,
        network_sharing_reviewed,
        acked_serving_share,
    )
    .await
    {
        Ok(remote) => {
            inner
                .prepared_pairings
                .lock()
                .unwrap()
                .remove(&prepared_key);
            remote
        }
        Err(failure) => {
            // Whatever was shown of it while it was under way goes.
            inner.remotes.refresh();
            // What this attempt's refused join said comes first; then how
            // this phone stands at each Relay now, which a refused join has
            // just changed where the Login there lapsed or stands under
            // another Account than the Server's.
            let relay_hint = refused_at(&failure).or_else(|| inner.relays.hint(&ways));
            return match relay_hint {
                // No way answered, or the one a Relay way's join was asked
                // at refused it for want of the login.
                Some(hint)
                    if (failure.code == SessionErrorCode::PairingConnectionFailed
                        && !failure.said_by_the_other)
                        || matches!(
                            failure.code,
                            SessionErrorCode::RelayLoginNeeded
                                | SessionErrorCode::RelayDifferentAccounts
                        ) =>
                {
                    login_needed(&hint)
                }
                _ => failed(failure),
            };
        }
    };
    let name = remote.name.clone();
    let turned = name.clone();
    // The Server is the one it was, so whatever each window remembered of it
    // under its old name it remembers under its new; and the window that
    // paired turns toward it.
    if let Some(replaced) = &replaced {
        inner.remotes.rename_turned(replaced, &name);
    }
    let (standing, unkept) = inner.remotes.turn(&window.outlook, &name, None);
    // The Pairing is made, so it is shown as made, kept or not: a record
    // that could not be written now is written whole by the next change.
    let shown = inner
        .keep_turn(unkept, move |record| {
            record.name = device_name;
            // Where the Workspace last turned toward on it is remembered
            // under its old name, it is remembered under its new.
            let remembered = replaced
                .as_ref()
                .and_then(|replaced| record.workspaces.remove(replaced));
            record.turned.retain(|held| Some(held) != replaced.as_ref());
            record.turn(&turned, standing.or(remembered));
        })
        .await;
    if let Err(error) = shown {
        tracing::warn!("a pairing was made but this phone's records were not kept: {error}");
    }
    inner.listing.follow(&inner.remotes.held());
    // Newly paired Remotes start passive until the user runs Check connectivity
    // (ADR-0124, #1176).
    inner.remotes.forget_ways(&name);
    inner.remotes.refresh();
    PairingOutcome::Paired { name }
}

/// Redeems `invite`, dialling its ways again while none answers, until
/// confirming has kept dialling as long as it does.
async fn keep_dialling(
    inner: &Inner,
    invite: ParsedInvite,
    remote_name: &str,
    device_name: &str,
    reviewed_network_sharing: Option<bool>,
    network_sharing_reviewed: bool,
    acked_serving_share: Option<bool>,
) -> Result<shaman_protocol::Remote, PairingFailure> {
    let until = tokio::time::Instant::now() + inner.timings.pairing_keeps_dialling;
    loop {
        let redeemed = inner
            .redeemer
            .redeem_as(
                invite.clone(),
                RedeemInviteRequest {
                    invite: String::new().into(),
                    name: Some(remote_name.to_owned()),
                    ways: Vec::new(),
                    pair_back: false,
                    network_sharing: reviewed_network_sharing,
                    network_sharing_reviewed,
                    acked_serving_share,
                    pair_back_grant: None,
                    pair_back_network_sharing: None,
                    pair_back_reviewed: false,
                },
                Redemption {
                    peer_name: Some(device_name.to_owned()),
                    replacing: true,
                    reviewed_network_sharing,
                    network_sharing_reviewed,
                    acked_serving_share,
                },
            )
            .await;
        match redeemed {
            Err(failure)
                if failure.code == SessionErrorCode::PairingConnectionFailed
                    && !failure.said_by_the_other
                    && tokio::time::Instant::now() + inner.timings.pairing_redial < until =>
            {
                tokio::time::sleep(inner.timings.pairing_redial).await;
            }
            redeemed => return redeemed,
        }
    }
}

/// A pairing no way answered but a Relay way past `hint`, which a login
/// leads past.
fn login_needed(hint: &RelayHint) -> PairingOutcome {
    let message = match hint {
        RelayHint::LoginNeeded { relay } => format!(
            "No way this invite offers answered. It offers the relay at {}, where this phone \
             needs to log in: log in there and pairing goes on by itself, or try again once this \
             phone can reach the server.",
            relays::shown(relay)
        ),
        RelayHint::OtherAccount { relay, account } => {
            relays::different_accounts(relay, account, "the server")
        }
    };
    PairingOutcome::LoginNeeded {
        message,
        login: hint.offer(),
        try_again: "Try again".to_owned(),
    }
}

/// What a Relay way's refused join says is in the way of `failure`, where
/// it says.
fn refused_at(failure: &PairingFailure) -> Option<RelayHint> {
    match failure.unreachable.clone()? {
        UnreachableReason::RelayLoginNeeded { relay } => Some(RelayHint::LoginNeeded { relay }),
        UnreachableReason::RelayDifferentAccounts { relay, account } => {
            Some(RelayHint::OtherAccount {
                relay,
                account: *account,
            })
        }
        _ => None,
    }
}

/// What a phone's confirmation screen reads from a version 2 Invite,
/// preserving the old, newer and malformed error categories alongside the
/// phone-worded message.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CategorisedInviteReading {
    Readable {
        invite: ReadInvite,
    },
    Unreadable {
        #[cfg_attr(not(test), allow(dead_code))]
        kind: shaman_pairing::invite_v2::InviteErrorKind,
        message: String,
    },
}

/// Phone-worded refusal for a version 2 Invite decode or preview error,
/// keeping older-machine errors distinct from local-app-update errors and
/// malformed invites (ADR-0118).
fn unread_v2(error: &shaman_pairing::invite_v2::InviteDecodeError) -> String {
    match error.kind() {
        shaman_pairing::invite_v2::InviteErrorKind::OlderVersion => {
            shaman_pairing::invite_v2::OLD_INVITE_MESSAGE.to_owned()
        }
        shaman_pairing::invite_v2::InviteErrorKind::NewerVersion => {
            "That invite is from a newer Shaman than this app can pair with; update the app"
                .to_owned()
        }
        shaman_pairing::invite_v2::InviteErrorKind::Malformed => error.message().to_owned(),
    }
}

/// Reads `text` as a version 2 Invite for the phone confirmation screen
/// without dialling anything.
fn read_categorised(inner: &Inner, text: &str) -> CategorisedInviteReading {
    let invite = match shaman_pairing::invite_v2::parse_user_invite_v2(text) {
        Ok(invite) => invite,
        Err(error) => {
            return CategorisedInviteReading::Unreadable {
                kind: error.kind(),
                message: unread_v2(&error),
            };
        }
    };
    let fingerprint = invite.serving_pin.to_hex();
    let held = inner
        .redeemer
        .records()
        .into_iter()
        .find(|stored| stored.server_pin == invite.serving_pin && !stored.uncommitted)
        .map(|stored| {
            (
                stored.remote.name,
                stored.remote.network_sharing.local_share,
            )
        });
    let hostname =
        shaman_pairing::invite_v2::shown_invite_hostname(&invite.hostname, &invite.serving_pin);
    CategorisedInviteReading::Readable {
        invite: build_read_invite(inner, fingerprint, hostname, &invite.ways, held),
    }
}

/// A pairing that failed with `failure`, in the words the confirmation
/// screen shows.
fn failed(failure: PairingFailure) -> PairingOutcome {
    // Refused across releases: in the phone's words, naming the side to
    // update, after which a fresh Invite pairs.
    if let Some(behind) = Behind::of_code(failure.code) {
        return PairingOutcome::Failed {
            message: behind.pairing_refused(),
            again: TryInstead::ScanAgain,
        };
    }
    match failure.code {
        SessionErrorCode::PairingConnectionFailed if failure.said_by_the_other => {
            PairingOutcome::Failed {
                message: failure.message,
                again: TryInstead::ScanAgain,
            }
        }
        SessionErrorCode::PairingConnectionFailed => PairingOutcome::Failed {
            message: "No way this invite offers answered. Check that the server is serving and \
                      that this phone can reach it."
                .to_owned(),
            again: TryInstead::TryAgain,
        },
        SessionErrorCode::RemoteNameConflict | SessionErrorCode::InvalidRemoteName => {
            PairingOutcome::RemoteNameRefused {
                message: failure.message,
            }
        }
        // Said in the phone's words: the Relay's own speak of a Server.
        SessionErrorCode::RelayCapReached => PairingOutcome::Failed {
            message: match failure.unreachable {
                Some(UnreachableReason::RelayCapReached { relay, limit }) => format!(
                    "The relay at {} joins at most {limit} connections at once for one account, \
                     and yours has as many. Try again once one ends.",
                    relays::shown(&relay)
                ),
                _ => "The relay joins no more connections for this account just now. Try again \
                      once one ends."
                    .to_owned(),
            },
            again: TryInstead::TryAgain,
        },
        // Where nothing said which Relay refused, still in the phone's words.
        SessionErrorCode::RelayLoginNeeded | SessionErrorCode::RelayDifferentAccounts => {
            PairingOutcome::Failed {
                message: "A relay this invite offers would not join this phone to the server. \
                          Check this phone's login there in Servers & device, then try again."
                    .to_owned(),
                again: TryInstead::TryAgain,
            }
        }
        SessionErrorCode::RemoteBusy => PairingOutcome::Failed {
            message: failure.message,
            again: TryInstead::TryAgain,
        },
        // Commit may already have reached the server and spent the invite;
        // never invite retrying the same invite automatically or by tap.
        SessionErrorCode::PairingOutcomeUnknown => PairingOutcome::Failed {
            message: failure.message,
            again: TryInstead::ScanAgain,
        },
        _ => PairingOutcome::Failed {
            message: failure.message,
            again: TryInstead::ScanAgain,
        },
    }
}

/// The name this phone holds the Server `invite` is from by, where it holds
/// it.
fn held_as(inner: &Inner, invite: &ParsedInvite) -> Option<String> {
    inner
        .redeemer
        .records()
        .into_iter()
        .find(|stored| stored.server_pin == invite.server_pin)
        .map(|stored| stored.remote.name)
}

/// Whether a phone dials `way`: every eligible direct way under `policy` and
/// every Relay way, never WSL vsock, unknown, or ineligible direct ways.
fn dialled(way: &Way, policy: DirectAddressPolicy) -> bool {
    match way {
        Way::Direct(address) => policy.is_eligible_socket_addr(*address),
        Way::Hostname { host, port } => {
            *port != 0 && shaman_pairing::DirectHostname::parse(host).is_ok()
        }
        Way::Relay(_) => true,
        Way::Wsl { .. } | Way::Unknown => false,
    }
}

#[cfg(test)]
mod tests {
    use shaman_pairing::invite_v2::{
        IdentityPin, InviteErrorKind, InviteToken, InviteV2, OLD_INVITE_MESSAGE, encode_invite_v2,
        parse_user_invite_v2,
    };

    use super::*;

    /// The phone must preserve the distinction between an old `shaman-v1-`
    /// invite (update the other machine), a newer invite or unknown-only ways
    /// (update this app), and a malformed invite.
    #[test]
    fn phone_v2_preview_preserves_old_newer_and_malformed_categories() {
        let old_err = parse_user_invite_v2("shaman-v1-eyJ3IjpbXX0").unwrap_err();
        assert_eq!(old_err.kind(), InviteErrorKind::OlderVersion);
        assert_eq!(unread_v2(&old_err), OLD_INVITE_MESSAGE);
        assert!(
            !unread_v2(&old_err).contains("update the app"),
            "an old v1 invite must ask to update the other machine, never this app"
        );

        let newer_err = parse_user_invite_v2("shaman-v3-AAAA").unwrap_err();
        assert_eq!(newer_err.kind(), InviteErrorKind::NewerVersion);
        assert_eq!(
            unread_v2(&newer_err),
            "That invite is from a newer Shaman than this app can pair with; update the app"
        );

        let malformed_err = parse_user_invite_v2("shaman-v2-@@@").unwrap_err();
        assert_eq!(malformed_err.kind(), InviteErrorKind::Malformed);
        assert_eq!(unread_v2(&malformed_err), malformed_err.message());
        assert!(
            !unread_v2(&malformed_err).contains("update the app"),
            "a malformed invite must not be rewritten as a local update"
        );

        let missing_prefix = parse_user_invite_v2("not-an-invite").unwrap_err();
        assert_eq!(missing_prefix.kind(), InviteErrorKind::Malformed);
        assert_eq!(
            unread_v2(&missing_prefix),
            "Invite must start with `shaman-`; was all of it copied?"
        );
    }

    #[test]
    fn phone_v2_preview_reads_valid_invite_and_sanitises_hostile_hostname() {
        use crate::pq_identity::test_enclave::{MemoryPhoneBlobStore, SoftwarePhoneEnclave};

        let dir = tempfile::tempdir().unwrap();
        let core = crate::ThinClient::open(
            dir.path().to_string_lossy().into_owned(),
            Arc::new(SoftwarePhoneEnclave::default()),
            Arc::new(MemoryPhoneBlobStore::default()),
            None,
        )
        .unwrap();

        let pin = IdentityPin::from_bytes([0xAB; 32]);
        let token = InviteToken::from_bytes([0xCD; 32]);
        let invite = encode_invite_v2(&InviteV2 {
            serving_pin: pin,
            token,
            hostname: "evil\u{202e}txt.exe".to_owned(),
            ways: vec![
                Way::Direct("192.168.1.20:7777".parse().unwrap()),
                Way::Relay("https://relay.example.com".to_owned()),
                Way::Wsl { port: 4096 },
            ],
        })
        .unwrap();

        let CategorisedInviteReading::Readable { invite: read } =
            read_categorised(&core.inner, &format!(" {}\n", invite.0))
        else {
            panic!("expected readable v2 invite");
        };
        assert_eq!(read.hostname, "eviltxt.exe");
        assert_eq!(read.remote_name, "eviltxt.exe");
        assert_eq!(read.fingerprint, pin.to_hex());
        assert_eq!(read.ways.len(), 3);
        assert_eq!(read.ways[0].note, None);
        assert_eq!(read.ways[1].note.as_deref(), Some("login needed"));
        assert_eq!(
            read.ways[2].note.as_deref(),
            Some("not dialled from a phone")
        );
        // `read_categorised` records offered Relays in `invited_relays`, enabling
        // pre-pairing Relay login checks through `offers_relay`.
        assert!(core.inner.offers_relay("https://relay.example.com"));
        assert!(!core.inner.offers_relay("https://other.example.com"));

        // Unseen-only hostname falls back to `machine <short-pin>`, and reading
        // a direct-only Invite replaces `invited_relays`.
        let invisible_invite = encode_invite_v2(&InviteV2 {
            serving_pin: pin,
            token: InviteToken::from_bytes([0xEF; 32]),
            hostname: "\u{202e}\u{200b}\u{2066}".to_owned(),
            ways: vec![Way::Direct("192.168.1.20:7777".parse().unwrap())],
        })
        .unwrap();
        let CategorisedInviteReading::Readable { invite: read } =
            read_categorised(&core.inner, &invisible_invite)
        else {
            panic!("expected readable invisible-hostname invite");
        };
        assert_eq!(read.hostname, format!("machine {}", pin.short_hex()));
        assert_eq!(read.remote_name, read.hostname);
        assert!(!core.inner.offers_relay("https://relay.example.com"));

        // Old / newer (both future prefix and unknown-only ways) / malformed
        // categories survive through `read_categorised`.
        assert_eq!(
            read_categorised(&core.inner, "shaman-v1-eyJ3IjpbXX0"),
            CategorisedInviteReading::Unreadable {
                kind: InviteErrorKind::OlderVersion,
                message: OLD_INVITE_MESSAGE.to_owned(),
            }
        );
        assert_eq!(
            read_categorised(&core.inner, "shaman-v9-AAAA"),
            CategorisedInviteReading::Unreadable {
                kind: InviteErrorKind::NewerVersion,
                message:
                    "That invite is from a newer Shaman than this app can pair with; update the app"
                        .to_owned(),
            }
        );
        // Frozen unknown-only-ways v2 invite (types 16 and 200) must also yield
        // NewerVersion with the phone's local-update message.
        let unknown_only_v2 = "shaman-v2-GMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZUIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRALMZ2XI5LSMUWW63TMPEIAGAICAPEAO4LVNFRS25RS";
        assert_eq!(
            read_categorised(&core.inner, unknown_only_v2),
            CategorisedInviteReading::Unreadable {
                kind: InviteErrorKind::NewerVersion,
                message:
                    "That invite is from a newer Shaman than this app can pair with; update the app"
                        .to_owned(),
            }
        );
        let CategorisedInviteReading::Unreadable { kind, message } =
            read_categorised(&core.inner, "shaman-v2-INVALID!")
        else {
            panic!("expected malformed invite");
        };
        assert_eq!(kind, InviteErrorKind::Malformed);
        assert_eq!(message, "Invite payload is malformed");

        drop(core);
    }

    #[test]
    fn failed_maps_outcome_unknown_and_server_refusal_to_scan_again() {
        let uncertain = failed(shaman_pairing::enrollment_outcome_unknown());
        assert!(matches!(
            uncertain,
            PairingOutcome::Failed {
                again: TryInstead::ScanAgain,
                ..
            }
        ));

        let server_refusal = failed(PairingFailure::said_by_the_other(
            SessionErrorCode::PairingConnectionFailed,
            "Serving server refused enrollment with HTTP 500",
        ));
        assert_eq!(
            server_refusal,
            PairingOutcome::Failed {
                message: "Serving server refused enrollment with HTTP 500".to_owned(),
                again: TryInstead::ScanAgain,
            }
        );

        let local_unreached = failed(PairingFailure::new(
            SessionErrorCode::PairingConnectionFailed,
            "could not reach",
        ));
        assert!(matches!(
            local_unreached,
            PairingOutcome::Failed {
                again: TryInstead::TryAgain,
                ..
            }
        ));
    }

    #[test]
    fn staged_thin_client_display_fixture_preserves_spelling_provenance_and_phone_dialability() {
        use shaman_pairing::{
            DirectPorts, HostnameSpec, ManualIpEndpoint, StagedInvitePreview, StagedOffer,
            StagedOfferInput,
        };

        let pin = IdentityPin::from_bytes([0xAB; 32]);
        let offer = StagedOffer::build(&StagedOfferInput {
            listener_ports: Some(DirectPorts::from_tcp(7777).unwrap()),
            automatic_ips: vec!["192.168.1.20:7777".parse().unwrap()],
            persistent_hostnames: vec![
                HostnameSpec::parse("Büro.Example").unwrap(),
                HostnameSpec::parse("Edge.Example.:443").unwrap(),
            ],
            omit_automatic_direct: false,
            invite_only_hostnames: vec![HostnameSpec::parse("Workstation.Local").unwrap()],
            manual_ips: vec![
                ManualIpEndpoint::parse("198.51.100.10:8443", DirectAddressPolicy::STANDARD)
                    .unwrap(),
            ],
            relays: vec!["https://relay.example".to_owned()],
            wsl_port: Some(4096),
            policy: DirectAddressPolicy::STANDARD,
        })
        .unwrap();

        let preview = StagedInvitePreview::from_offer("suggested-host.example", pin, &offer);

        // Project the shared model directly into thin-client `OfferedWay` rows
        // (matching `build_read_invite`'s presentation contract).
        let offered: Vec<OfferedWay> = preview
            .ways
            .iter()
            .map(|entry| OfferedWay {
                address: entry.address.clone(),
                note: (!entry.dialable_on_thin_client)
                    .then(|| "not dialled from a phone".to_owned()),
                login: None,
            })
            .collect();

        assert_eq!(preview.suggested_name, "suggested-host.example");
        assert_eq!(
            offered
                .iter()
                .map(|w| w.address.as_str())
                .collect::<Vec<_>>(),
            vec![
                "192.168.1.20:7777",
                "Büro.Example:7777",
                "Edge.Example.:443",
                "198.51.100.10:8443",
                "Workstation.Local:7777",
                "WSL vsock 4096",
                "https://relay.example",
            ]
        );
        // Every IP, hostname (persistent + invite-only, bare + explicit), and
        // Relay is dialable on a phone; only WSL carries the phone non-dial note.
        assert_eq!(offered[1].note, None);
        assert_eq!(offered[2].note, None);
        assert_eq!(offered[4].note, None);
        assert_eq!(offered[5].note.as_deref(), Some("not dialled from a phone"));
        assert!(
            offered
                .iter()
                .all(|w| !w.address.contains("suggested-host.example")),
            "suggested display name must never appear as an offered dial way"
        );
    }
}
