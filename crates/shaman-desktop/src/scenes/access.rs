//! The scenes of who may do what: the Peers paired with this machine's Server and what each may do here, and what a
//! Remote that does not let this side do everything leaves of the window.

use shaman_client_model::entrance::ClientEvent;
use shaman_protocol::{
    ApprovalPosture, ApprovalPostureApplication, ApprovalSubject, ClaudePermissionMode, Outlook,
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

/// The settings view open on Orchestration, scrolled to "Paired peers" at its foot.
pub(super) fn pose_peers(window: &mut Window) {
    working(window, Platform::current());
    let now = window.session_clock.now();
    fixtures::peers(window, paired_peers(now));
    window.settings.pose_open();
    window.settings.group = shaman_protocol::settings::SettingGroup::Orchestration;
    window.settings.preview_scroll_bottom = true;
}

/// "Paired peers" with the connected Peer's editor open and its agents' access taken away, which says what that stops.
pub(super) fn pose_peer_edited(window: &mut Window) {
    pose_peers(window);
    let peer = window.model.peers()[0].clone();
    fixtures::peers(window, vec![peer.clone()]);
    window.settings.peers.pose_edit(&peer, |draft| {
        draft.toggle(PeerCapability::AgentsRemote);
        draft.set_posture_ceiling(PostureCeiling::Routine);
    });
}

/// The confirmation over the settings view before one Peer is removed, or all of them.
pub(super) fn pose_peer_removal(window: &mut Window, every: bool) {
    pose_peers(window);
    let one = window.model.peers()[0].id.clone();
    window.settings.peers.pose_removal((!every).then_some(one));
}

/// "Paired peers" with the inline connection-sharing expansion review open,
/// naming locally known authorised readers and explaining remote/future viewers.
pub(super) fn pose_peer_sharing_review(window: &mut Window) {
    pose_peers(window);
    let target_id = window.model.peers()[0].id.clone();
    window.settings.peers.pose_sharing_review(target_id, false);
}

/// "Paired peers" showing a pending offline withdrawal warning on one peer and
/// an older unsupported peer ("Update …") beside it.
pub(super) fn pose_peer_sharing_warning(window: &mut Window) {
    pose_peers(window);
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

/// "Paired peers" showing a refusal banner after a sharing change failed.
pub(super) fn pose_peer_sharing_refusal(window: &mut Window) {
    pose_peers(window);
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
    pose_peers(window);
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

/// "Paired peers" expanding `network:read` on a peer, showing the inline
/// disclosure and local preview of currently eligible shared relationships
/// (excluding private relationships; #1274, #1292).
pub(super) fn pose_peer_network_read_review(window: &mut Window) {
    pose_peers(window);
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

/// Invite-creation review inside Settings -> Orchestration showing inline
/// disclosure, Operate + sharing on defaults, and the local preview of
/// confirmed-shared eligible relationships (excluding private ones; #1292).
pub(super) fn pose_pairing_invite_review(window: &mut Window) {
    pose_peers(window);
    window.settings.preview_scroll_bottom = false;
    let mut shared_remote = fixtures::granting("studio", PeerGrantPreset::Operate.grant());
    shared_remote.network_sharing.set_local_share(true);
    shared_remote.network_sharing.apply_remote_choice(true, 1);
    shared_remote.network_sharing.apply_ack(1);
    let private_remote = fixtures::granting("vault", PeerGrantPreset::Operate.grant());
    fixtures::remotes(window, vec![shared_remote, private_remote]);
    window
        .settings
        .pairing
        .pose_invite_review(vec![shaman_protocol::Way::Direct(
            "192.168.1.20:7777".parse().expect("valid direct way"),
        )]);
}

/// Post-preparation pairing confirmation inside Settings -> Orchestration
/// showing actual proposed `network:read` access, both sharing choices,
/// reverse pair-back controls, and cancellation assurance (#1292).
pub(super) fn pose_pairing_prepare_review(window: &mut Window) {
    pose_peers(window);
    window.settings.preview_scroll_bottom = false;
    let way = shaman_protocol::Way::Direct("192.168.1.20:7777".parse().expect("valid direct way"));
    window.settings.pairing.pose_prepare_review(
        shaman_protocol::InviteText("shaman-v2-example".to_owned()),
        shaman_protocol::InvitePreview {
            hostname: "Studio".to_owned(),
            fingerprint: "aa".repeat(32),
            ways: vec![way],
            reaches_here: false,
        },
        shaman_protocol::PreparedInvite {
            hostname: "Studio".to_owned(),
            fingerprint: "aa".repeat(32),
            grant: PeerGrantPreset::Operate.grant().into(),
            serving_share: Some(true),
            supports_network_sharing_review: true,
            retained_identity: false,
            existing_local_share: None,
            initial_local_share: true,
        },
    );
}

/// Reviewing a held reverse pair-back offer from a supporting peer (#1292).
pub(super) fn pose_pairing_offer_review(window: &mut Window) {
    pose_peers(window);
    window.settings.preview_scroll_bottom = false;
    window
        .settings
        .pairing
        .pose_held_offers(vec![shaman_protocol::HeldOffer {
            id: uuid::Uuid::from_u128(0x1292_0001),
            peer: "MacBook".to_owned(),
            fingerprint: "bb".repeat(32),
            made_at: shaman_protocol::SessionTimestamp(0),
            offered_name: "macbook".to_owned(),
            notice: false,
            answer: None,
            proposed_network_read: Some(false),
            peer_network_sharing: Some(true),
            supports_network_sharing_review: true,
        }]);
}

/// Reviewing a held legacy reverse pair-back offer that starts private and
/// names the side to update (#1292).
pub(super) fn pose_pairing_offer_legacy(window: &mut Window) {
    pose_peers(window);
    window.settings.preview_scroll_bottom = false;
    window
        .settings
        .pairing
        .pose_held_offers(vec![shaman_protocol::HeldOffer {
            id: uuid::Uuid::from_u128(0x1292_0002),
            peer: "LegacyMac".to_owned(),
            fingerprint: "cc".repeat(32),
            made_at: shaman_protocol::SessionTimestamp(0),
            offered_name: "legacymac".to_owned(),
            notice: false,
            answer: None,
            proposed_network_read: None,
            peer_network_sharing: None,
            supports_network_sharing_review: false,
        }]);
}

/// The Remote every scene below is turned toward or lists.
fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

/// Attached, paired with "studio", which grants this side `grant`, and turned toward it.
fn toward_studio(window: &mut Window, grant: PeerGrant) {
    attached(window, Platform::current());
    fixtures::remotes(window, vec![fixtures::granting("studio", grant)]);
    fixtures::turned(window, studio());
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
/// slim row for its Sessions among this machine's under Everywhere.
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
    fixtures::everywhere_listing(
        window,
        remotes(PeerGrantPreset::Full.grant()),
        vec![
            (
                Outlook::Local,
                vec![fixtures::listed_at(&here, TITLES[1], now)],
            ),
            (studio(), vec![fixtures::listed_at(&there, TITLES[0], now)]),
        ],
    );
    fixtures::turned(window, studio());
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
pub(super) fn pose_outlook_menu(window: &mut Window) {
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
