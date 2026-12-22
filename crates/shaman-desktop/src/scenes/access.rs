//! The scenes of who may do what: the Peers paired with this machine's Server and what each may do here, and what a
//! Remote that does not let this side do everything leaves of the window.

use shaman_client_model::entrance::ClientEvent;
use shaman_protocol::{
    ApprovalPosture, ApprovalPostureApplication, ApprovalSubject, ClaudePermissionMode, Origin,
    PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, SessionApprovalPosture,
    SessionErrorCode, SessionSnapshot, SessionTimestamp,
};

use super::{TITLES, attached, pose_workspace_picker, working};
use crate::fixtures;
use crate::platform::Platform;
use crate::window::Window;

const HOUR: u64 = 3_600_000;

/// The Peers of this machine's Server in a scene: one connected, one last seen a while ago and paused, and one too old
/// to be let in, paired before that was kept.
pub(super) fn paired_peers(now: SessionTimestamp) -> Vec<shaman_protocol::Peer> {
    let before = |ago: u64| Some(fixtures::before(now, ago));
    vec![
        shaman_protocol::Peer {
            connected: true,
            paired_at: before(26 * 24 * HOUR),
            last_seen_at: before(0),
            ..fixtures::peer("travel-laptop", "ab12cd34", PeerGrantPreset::Full.grant())
        },
        shaman_protocol::Peer {
            paired_at: before(5 * 24 * HOUR),
            last_seen_at: before(3 * HOUR),
            ..fixtures::peer(
                "iPhone",
                "77aa01ef",
                PeerGrant::new([], PostureCeiling::Routine),
            )
        },
        shaman_protocol::Peer {
            behind: true,
            ..fixtures::peer(
                "build-box",
                "0f9e8d7c",
                PeerGrant::new(
                    [PeerCapability::SessionsRead, PeerCapability::UsageRead],
                    PostureCeiling::Ask,
                ),
            )
        },
    ]
}

/// Local relay management, including the two distinct actions for a pin and a saved login.
pub(super) fn pose_relays(window: &mut Window, pinned: bool, review: bool) {
    use shaman_protocol::{Relay, RelayAccount, RelayListing, RelayState};
    working(window, Platform::current());
    let address = "https://relay.example";
    let entry = Relay {
        address: address.into(),
        state: RelayState::LoggedIn,
        unreachable: None,
        account: Some(RelayAccount {
            provider: "GitHub".into(),
            username: "alex".into(),
        }),
        login: None,
        serve_through: true,
        login_needed_notice: None,
        pinned_in: pinned.then(|| "~/shaman.jsonc".into()),
    };
    let mut relays = vec![entry];
    if !pinned && !review {
        relays.push(Relay {
            address: "https://west.example".into(),
            state: RelayState::LoginNeeded,
            unreachable: None,
            account: None,
            login: None,
            serve_through: false,
            login_needed_notice: None,
            pinned_in: None,
        });
    }
    let instance = window
        .model
        .connection()
        .identity()
        .map_or(uuid::Uuid::from_u128(1323), |i| i.instance_id);
    fixtures::relay_listing(
        window,
        RelayListing {
            instance,
            revision: 1,
            relays,
        },
    );
    window.settings.pose_open();
    window.settings.group = shaman_protocol::settings::SettingGroup::RemoteAccess;
    window.settings.preview_scroll_bottom = true;
    if review {
        window.model.review_relay_removal(address);
    }
}

/// The settings view open on Remote access, scrolled to "Paired machines" at its foot.
pub(super) fn pose_peers(window: &mut Window) {
    pose_peer_list(window);
    window.settings.preview_scroll_bottom = false;
    window.settings.peers.preview_machines = true;
    let mut studio = fixtures::granting("studio", PeerGrantPreset::Observe.grant());
    studio
        .fingerprint
        .clone_from(&window.model.peers()[0].fingerprint);
    studio.status = shaman_protocol::RemoteStatus::Unavailable;
    fixtures::remotes(window, vec![studio]);
}

pub(super) fn pose_edit(window: &mut Window, invalid: bool) {
    pose_peers(window);
    let _ = window
        .model
        .apply(shaman_client_model::entrance::ClientEvent::Lifecycle {
            event: Box::new(fixtures::identity_standing()),
            moment: std::time::Instant::now(),
        });
    window.settings.peers.preview_machines = false;
    window.settings.peers.preview_editor = true;
    let remote = window.model.remotes().listed()[0].clone();
    window.settings.peers.manage(remote.fingerprint.clone());
    window.model.remote_editor().open(&remote);
    let name = if invalid { "Everywhere" } else { "studio" };
    window.settings.remote_name = rune::TextEdit::new(name);
    if invalid {
        window.model.remote_editor().set_name(name);
        window.model.save_remote();
    }
}

fn pose_managed_peers(window: &mut Window) {
    pose_peer_list(window);
    fixtures::remotes(window, Vec::new());
    let _ = window
        .model
        .apply(shaman_client_model::entrance::ClientEvent::Lifecycle {
            event: Box::new(fixtures::identity_standing()),
            moment: std::time::Instant::now(),
        });
    for peer in window.model.peers() {
        window.settings.peers.manage(peer.fingerprint.clone());
    }
}

fn pose_peer_list(window: &mut Window) {
    working(window, Platform::current());
    let now = window.session_clock.now();
    fixtures::peers(window, paired_peers(now));
    window.settings.pose_open();
    window.settings.group = shaman_protocol::settings::SettingGroup::RemoteAccess;
    window.settings.preview_scroll_bottom = true;
}

/// "Paired machines" with the connected Peer's editor open and its agents' access taken away, which says what that stops.
pub(super) fn pose_peer_edited(window: &mut Window) {
    pose_managed_peers(window);
    let peer = window.model.peers()[0].clone();
    fixtures::peers(window, vec![peer.clone()]);
    window.settings.peers.pose_edit(&peer, |draft| {
        draft.toggle(PeerCapability::AgentsRemote);
        draft.set_posture_ceiling(PostureCeiling::Routine);
    });
}

/// The confirmation over the settings view before one Peer is removed, or all of them.
pub(super) fn pose_peer_removal(window: &mut Window, every: bool) {
    pose_managed_peers(window);
    let one = &window.model.peers()[0];
    window
        .settings
        .peers
        .pose_removal((!every).then_some(one), window.model.inbound_review());
}

/// "Paired machines" with the inline connection-sharing expansion review open,
/// naming locally known authorised readers and explaining remote/future viewers.
pub(super) fn pose_peer_sharing_review(window: &mut Window) {
    pose_managed_peers(window);
    let target_id = window.model.peers()[0].id.clone();
    window.settings.peers.pose_sharing_review(target_id, false);
}

/// "Paired machines" showing a pending offline withdrawal warning on one peer and
/// an older unsupported peer ("Update …") beside it.
pub(super) fn pose_peer_sharing_warning(window: &mut Window) {
    pose_managed_peers(window);
    let mut peers = window.model.peers().to_vec();
    if let Some(first) = peers.first_mut() {
        first.network_sharing.set_local_share(true);
        first.network_sharing.apply_remote_choice(true, 1);
        first.network_sharing.apply_ack(1);
        first.network_sharing.set_local_share(false);
    }
    if let Some(last) = peers.last_mut() {
        last.network_sharing.mark_remote_supported(false);
    }
    fixtures::peers(window, peers);
}

/// "Paired machines" showing a refusal banner after a sharing change failed.
pub(super) fn pose_peer_sharing_refusal(window: &mut Window) {
    pose_managed_peers(window);
    let target_id = window.model.peers()[0].id.clone();
    window
        .settings
        .peers
        .pose_sharing_refusal(target_id, "Shaman's server isn't answering.".to_owned());
}

/// "Network sharing" fleet review section showing mixed incoming and outgoing
/// directed pairings (online, offline, private, shared, paused, unsupported,
/// pending offline withdrawal warning, and outgoing aliases).
pub(super) fn pose_network_sharing(window: &mut Window) {
    pose_peer_list(window);
    let mut peers = window.model.peers().to_vec();
    if let Some(first) = peers.first_mut() {
        first.network_sharing.set_local_share(true);
        first.network_sharing.apply_remote_choice(true, 1);
        first.network_sharing.apply_ack(1);
    }
    if let Some(last) = peers.last_mut() {
        last.network_sharing.mark_remote_supported(false);
    }
    fixtures::peers(window, peers);

    let mut studio = fixtures::granting("studio", PeerGrantPreset::Operate.grant());
    studio.fingerprint = "1122334455667788".to_owned();
    studio.network_sharing.set_local_share(true);
    studio.network_sharing.apply_remote_choice(true, 1);
    studio.network_sharing.apply_ack(1);
    studio.network_sharing.set_local_share(false);

    let mut studio_alias = fixtures::granting("studio-backup", PeerGrantPreset::Operate.grant());
    studio_alias.fingerprint = "1122334455667788".to_owned();
    studio_alias.network_sharing = studio.network_sharing.clone();

    let mut mini = fixtures::granting("mac-mini", PeerGrantPreset::Observe.grant());
    mini.fingerprint = "9988776655443322".to_owned();

    fixtures::remotes(window, vec![studio, studio_alias, mini]);
}

/// "Network sharing" with a mixed multi-selection and the bulk
/// `Grant read access` expansion review open, previewing locally disclosable
/// relationships and showing skipped paused/outgoing pairings.
pub(super) fn pose_network_sharing_bulk_read(window: &mut Window) {
    pose_network_sharing(window);
    let keys: Vec<_> = shaman_client_model::network_sharing::fleet_pairing_entries(
        window.model.peers(),
        window.model.remotes().listed(),
    )
    .into_iter()
    .map(|entry| entry.key)
    .collect();
    window.settings.fleet_sharing.pose_bulk_review(
        keys,
        shaman_client_model::network_sharing::FleetBulkAction::GrantNetworkRead,
        false,
    );
}

/// "Network sharing" with a mixed multi-selection and the bulk
/// `Share connection details` expansion review open, naming locally known
/// authorised readers and excluding paused/unsupported pairings.
pub(super) fn pose_network_sharing_bulk_share(window: &mut Window) {
    pose_network_sharing(window);
    let keys: Vec<_> = shaman_client_model::network_sharing::fleet_pairing_entries(
        window.model.peers(),
        window.model.remotes().listed(),
    )
    .into_iter()
    .map(|entry| entry.key)
    .collect();
    window.settings.fleet_sharing.pose_bulk_review(
        keys,
        shaman_client_model::network_sharing::FleetBulkAction::EnableSharing,
        false,
    );
}

/// "Network sharing" showing a refusal banner after one pairing in a batch
/// failed to update.
pub(super) fn pose_network_sharing_refusal(window: &mut Window) {
    pose_network_sharing(window);
    let entries = shaman_client_model::network_sharing::fleet_pairing_entries(
        window.model.peers(),
        window.model.remotes().listed(),
    );
    if let Some(first) = entries.first() {
        window.settings.fleet_sharing.pose_refusal(
            first.key.clone(),
            first.direction_label.clone(),
            "Shaman's server isn't answering.".to_owned(),
        );
    }
}

/// "Paired machines" expanding `network:read` on a peer, showing the inline
/// disclosure and local preview of currently eligible shared relationships
/// (excluding private relationships; #1274, #1292).
pub(super) fn pose_peer_network_read_review(window: &mut Window) {
    pose_managed_peers(window);
    let mut peers = window.model.peers().to_vec();
    // Ensure the edited peer starts without `network:read` so toggling it on
    // opens the inline expansion review panel with the local eligible preview.
    if let Some(target_peer) = peers.first_mut() {
        target_peer.grant = PeerGrantPreset::Operate.unreviewed_grant().into();
    }
    // Mark one peer as confirmed shared (appears in local eligible preview)
    // and keep another private (excluded from preview).
    if let Some(shared_peer) = peers.get_mut(1) {
        shared_peer.network_sharing.set_local_share(true);
        shared_peer.network_sharing.apply_remote_choice(true, 1);
        shared_peer.network_sharing.apply_ack(1);
    }
    let mut shared_remote = fixtures::granting("studio", PeerGrantPreset::Operate.grant());
    shared_remote.network_sharing.set_local_share(true);
    shared_remote.network_sharing.apply_remote_choice(true, 1);
    shared_remote.network_sharing.apply_ack(1);
    let private_remote = fixtures::granting("vault", PeerGrantPreset::Operate.grant());
    fixtures::remotes(window, vec![shared_remote, private_remote]);
    fixtures::peers(window, peers);
    let target = window.model.peers()[0].clone();
    window
        .settings
        .peers
        .pose_edit(&target, |draft| draft.toggle(PeerCapability::NetworkRead));
}

/// The Remote every scene below has its Landing on or lists.
fn studio() -> Origin {
    Origin::Remote("studio".to_owned())
}

/// Attached, paired with "studio", which grants this side `grant`, and has the Landing.
fn toward_studio(window: &mut Window, grant: PeerGrant) {
    attached(window, Platform::current());
    fixtures::remotes(window, vec![fixtures::granting("studio", grant)]);
    fixtures::landing_moved(window, studio());
}

fn operating_to(ceiling: PostureCeiling) -> PeerGrant {
    PeerGrant::new(
        PeerGrantPreset::Operate.capabilities().iter().copied(),
        ceiling,
    )
}

fn claude(permission_mode: ClaudePermissionMode) -> ApprovalPosture {
    ApprovalPosture::Claude { permission_mode }
}

fn under(posture: ApprovalPosture) -> Option<SessionApprovalPosture> {
    Some(SessionApprovalPosture {
        value: posture,
        pinned: true,
        application: ApprovalPostureApplication::Applied,
        clamped: false,
    })
}

/// Turned toward "studio", which grants `grant`, its one Session open as `edit` leaves it, with a draft in the composer.
pub(super) fn open_on_studio(
    window: &mut Window,
    grant: PeerGrant,
    edit: impl FnOnce(&mut SessionSnapshot),
) {
    toward_studio(window, PeerGrantPreset::Full.grant());
    let catalog = fixtures::sample_model_catalog();
    let selection = catalog.providers[0].models[0].default_agent_selection();
    window
        .model
        .model_picker_mut()
        .adopt_catalog(studio(), catalog);
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, TITLES[0]);
    snapshot.session.agent_selection = Some(selection);
    fixtures::settled_conversation(&mut snapshot, 1);
    edit(&mut snapshot);
    let now = window.sidebar.clock.now();
    let mut listed = fixtures::listed_at(&session, TITLES[0], now);
    fixtures::summary_of(&mut listed)
        .standing_inputs
        .pending_approvals = snapshot.pending_approvals.to_vec();
    fixtures::listing(window, vec![listed]);
    fixtures::open(window, snapshot);
    window.composer.text = "Then run it on the build box".to_owned();
    window.composed();
    fixtures::remotes(window, vec![fixtures::granting("studio", grant)]);
}

/// A Session that may only be read, waiting on an Approval: the line in the composer's place, the Approval a row among
/// others, and "read-only" after the Remote's name.
pub(super) fn pose_read_only(window: &mut Window) {
    open_on_studio(window, PeerGrantPreset::Observe.grant(), |snapshot| {
        let (working, _) = fixtures::still_working(snapshot);
        fixtures::pending_approval(
            snapshot,
            working,
            ApprovalSubject::Command {
                command: "cargo nextest run".to_owned(),
                cwd: Some(fixtures::workspace()),
                actions: Vec::new(),
            },
            None,
            None,
        );
    });
}

/// The Landing of a Remote whose Sessions may only be read.
pub(super) fn pose_read_only_landing(window: &mut Window) {
    toward_studio(window, PeerGrantPreset::Observe.grant());
    let session = fixtures::session();
    let now = window.sidebar.clock.now();
    fixtures::listing(window, vec![fixtures::listed_at(&session, TITLES[1], now)]);
}

/// A Remote that paused this side while one of its Sessions was open: the Transcript as it was last read, and one
/// slim row for its Sessions among this machine's.
pub(super) fn pose_paused(window: &mut Window) {
    attached(window, Platform::current());
    let (here, there) = (fixtures::session(), fixtures::session());
    let now = window.sidebar.clock.now();
    let remotes = |grant| {
        vec![
            fixtures::granting("studio", grant),
            fixtures::granting(
                "desk",
                PeerGrant::new([PeerCapability::UsageRead], PostureCeiling::Ask),
            ),
        ]
    };
    fixtures::listing_across(
        window,
        remotes(PeerGrantPreset::Full.grant()),
        vec![
            (
                Origin::Local,
                vec![fixtures::listed_at(&here, TITLES[1], now)],
            ),
            (studio(), vec![fixtures::listed_at(&there, TITLES[0], now)]),
        ],
    );
    fixtures::landing_moved(window, studio());
    let mut snapshot = fixtures::snapshot(&there, TITLES[0]);
    fixtures::settled_conversation(&mut snapshot, 2);
    fixtures::open(window, snapshot);
    fixtures::remotes(window, remotes(PeerGrant::new([], PostureCeiling::Routine)));
}

/// The Landing of a Remote that paused this side.
pub(super) fn pose_paused_landing(window: &mut Window) {
    toward_studio(window, PeerGrant::new([], PostureCeiling::Routine));
}

/// The Sidebar's selector open, each Remote saying what it lets this side do but for one too old to.
pub(super) fn pose_scope_menu(window: &mut Window) {
    toward_studio(window, PeerGrantPreset::Operate.grant());
    fixtures::remotes(
        window,
        vec![
            fixtures::granting("studio", PeerGrantPreset::Operate.grant()),
            fixtures::granting("desk", PeerGrantPreset::Full.grant()),
            fixtures::granting("build-box", PeerGrant::new([], PostureCeiling::Ask)),
            fixtures::remote("attic", "a1", shaman_protocol::RemoteStatus::Available),
        ],
    );
    window.sidebar.choosing_scope = true;
}

/// A Session running past this side's limit: the banner over a composer that keeps its draft and sends nothing.
pub(super) fn pose_above_ceiling(window: &mut Window) {
    open_on_studio(window, operating_to(PostureCeiling::Routine), |snapshot| {
        snapshot.session.approval_posture = under(claude(ClaudePermissionMode::BypassPermissions));
    });
}

/// The Landing of a Remote whose Setting gives more than its limit leaves this side, so that it reads "(capped)".
pub(super) fn pose_capped_landing(window: &mut Window) {
    toward_studio(window, operating_to(PostureCeiling::Ask));
    let mut catalog = fixtures::sample_model_catalog();
    catalog.providers[0].approval_posture = Some(claude(ClaudePermissionMode::AcceptEdits));
    let selection = catalog.providers[0].models[0].default_agent_selection();
    window
        .model
        .model_picker_mut()
        .adopt_catalog(studio(), catalog);
    let _ = window.model.apply(ClientEvent::Reader(
        shaman_client_model::entrance::ReaderAct::ChooseAgentSelection(selection),
    ));
    fixtures::landing_in_repository(window);
}

/// The Model Picker over a Session above this side's limit, `ceiling`: the postures past it, and the Setting, disabled with why,
/// and, where `with_mode`, an ACP Provider's mode too.
pub(super) fn pose_capped_picker(window: &mut Window, ceiling: PostureCeiling, with_mode: bool) {
    open_on_studio(window, operating_to(ceiling), |snapshot| {
        snapshot.session.approval_posture = under(claude(ClaudePermissionMode::BypassPermissions));
    });
    let mut catalog = fixtures::sample_model_catalog();
    catalog.providers[0].approval_posture = Some(claude(ClaudePermissionMode::BypassPermissions));
    if with_mode {
        let model = &mut catalog.providers[0].models[0];
        let mut mode = model.options[0].clone();
        mode.id = shaman_protocol::ModelOptionId::new("mode");
        mode.label = "Mode".to_owned();
        mode.description = None;
        mode.role = shaman_protocol::ModelOptionRole::Mode;
        model.options.push(mode);
    }
    window
        .model
        .model_picker_mut()
        .adopt_catalog(studio(), catalog);
    window.open_model_picker();
}

/// The Workspace Picker of a Remote whose directories may not be browsed.
pub(super) fn pose_no_browsing(window: &mut Window) {
    toward_studio(
        window,
        PeerGrant::new(
            [
                PeerCapability::SessionsRead,
                PeerCapability::SessionsOperate,
            ],
            PostureCeiling::Unrestricted,
        ),
    );
    pose_workspace_picker(window);
}

/// The metrics view over a Remote that does not let this side read its usage.
pub(super) fn pose_no_metrics(window: &mut Window) {
    toward_studio(window, PeerGrantPreset::Observe.grant());
    window.open_metrics();
    window.choose_metrics_machine(Origin::Remote("studio".to_owned()));
}

/// A remote Subagent whose Approval Posture its Server lowered to this side's limit.
pub(super) fn pose_capped_subagent(window: &mut Window) {
    super::pose_remote_tree(window, super::RemoteTreePose::RemoteOpen);
    let Some(mut snapshot) = window.model.open().snapshot().cloned() else {
        return;
    };
    snapshot.revision.0 += 1;
    snapshot.session.approval_posture =
        under(claude(ClaudePermissionMode::AcceptEdits)).map(|posture| SessionApprovalPosture {
            clamped: true,
            ..posture
        });
    let _ = window.model.apply(ClientEvent::Session {
        event: shaman_client_model::events::SessionEvent::snapshot(snapshot),
        moment: std::time::Instant::now(),
    });
}

/// A Session its Remote refused to begin for what this side may not do there: why, no way to ask again, and the Prompt
/// back in the composer.
pub(super) fn pose_forbidden_beginning(window: &mut Window) {
    toward_studio(window, operating_to(PostureCeiling::Routine));
    fixtures::landing_in_repository(window);
    fixtures::first_prompt(window, TITLES[0]);
    let Some(prompt_id) = window.model.provisional().map(|claim| claim.prompt().id) else {
        return;
    };
    let Some(attempt) = window.model.current_creation_attempt() else {
        return;
    };
    let _ = window.apply(ClientEvent::SessionCreationFailed {
        attempt,
        prompt_id,
        code: Some(SessionErrorCode::PeerPostureCeilingExceeded),
        error: "That approval posture is past what this server allows you.".to_owned(),
    });
    window.show_draft();
}

pub(super) fn pose_peer_resume(window: &mut Window) {
    pose_managed_peers(window);
    let mut peer = window.model.peers()[0].clone();
    peer.saved_grant = Some(PeerGrantPreset::Observe.grant());
    peer.grant = PeerGrant::new([], PostureCeiling::Routine).into();
    fixtures::peers(window, vec![peer.clone()]);
    window.settings.peers.pose_edit(&peer, |_| {});
}

pub(super) fn pose_login(window: &mut Window, failed: bool) {
    use shaman_client_model::relays::{Answer, LoginAnswer, Outcome};
    use shaman_protocol::{
        RelayLogin, RelayLoginInstructions, RelayLoginOutcome, RelayLoginStanding,
    };
    pose_relays(window, true, false);
    let mut list = window.model.access_reading().relays.clone().unwrap();
    let address = list.relays[0].address.clone();
    let operation = window.model.relay_login_operation(&address, true).unwrap();
    window.model.ask_relay(operation, 0);
    let ticket = window.model.take_relay_request().unwrap().ticket;
    let login = RelayLogin {
        attempt: uuid::Uuid::from_u128(1324),
        outcome: RelayLoginOutcome::Pending,
        instructions: Some(RelayLoginInstructions {
            verification_uri: "https://example.org/device".into(),
            user_code: "SAMP-LE42".into(),
        }),
    };
    let attempt = login.attempt;
    list.revision += 1;
    list.relays[0].login = Some(login.clone());
    window.model.take_relay_answer(Answer {
        ticket,
        outcome: Outcome::Login(Box::new(LoginAnswer {
            address,
            problem: None,
            refreshed: Some(list.public_progress()),
            result: Ok(RelayLoginStanding::Begun { login }),
        })),
    });
    if failed {
        window.model.relay_browser_failed(attempt);
    }
}

pub(super) fn pose_expired_login(window: &mut Window) {
    pose_login(window, false);
    let mut listing = window.model.access_reading().relays.clone().unwrap();
    listing.revision += 1;
    listing.relays[0].login.as_mut().unwrap().outcome =
        shaman_protocol::RelayLoginOutcome::Refused {
            reason: shaman_protocol::RelayLoginRefusal::Expired,
            message: "The code was not entered in time".into(),
        };
    fixtures::relay_listing(window, listing);
}

pub(super) fn pose_offer(window: &mut Window, pose: crate::settings::peers::offers::Pose) {
    if matches!(pose, crate::settings::peers::offers::Pose::Notice) {
        working(window, Platform::current());
    } else {
        pose_managed_peers(window);
    }
    let peer = paired_peers(window.session_clock.now()).remove(0);
    fixtures::peers(window, vec![peer]);
    fixtures::remotes(window, vec![]);
    let _ = window.apply(shaman_client_model::entrance::ClientEvent::Lifecycle {
        event: Box::new(fixtures::identity_standing()),
        moment: std::time::Instant::now(),
    });
    window.pose_offer(pose);
}
