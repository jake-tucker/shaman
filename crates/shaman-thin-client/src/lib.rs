//! The thin Client's core: everything the iOS app is but its screen (ADR-0080).
//!
//! Swift makes one [`ThinClient`] from a directory in the app's container and
//! the signer of this phone's identity key: the device's core, opened once
//! however many windows the app shows. Each window asks it for a
//! [`ThinClientWindow`], a Client of its own over it, and reaches through
//! that what it holds for itself.
//! What a screen shows crosses as a finished model, whole on every change, to
//! a listener Swift hands in, which hears the current value at once; an act is
//! an async call that returns once it is done, with nothing but success, what
//! it changed arriving by the listener. Everything the core keeps is in that
//! one directory, which Swift keeps out of every backup, and all of it is of
//! the one key the signer signs with.
//!
//! This is the one crate that knows of UniFFI. What it hands Swift carries no
//! compatibility promise: the app and its core are always built together.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use shaman_client::SessionCommandTimings;
use shaman_client_model::remotes::{RemoteChosen, choose_to_begin_on};
use shaman_pairing::{IdentityMaterial, PairingProtocol, Redeemer, RedeemerTimings};
use shaman_protocol::AgentSelection;
use tokio::{
    runtime::Runtime,
    sync::{Mutex as AsyncMutex, watch},
    task::JoinHandle,
};

mod acts;
mod answers;
mod beginning;
mod behind;
mod blocks;
mod conversation;
mod device;
mod drafts;
mod frame;
mod intervention;
mod lan_discovery;
mod landing;
mod listing;
mod mermaid;
mod models;
mod network_map;
mod network_map_remote;
mod network_sharing;
mod notices;
mod pairing;
mod picker;
mod pq_identity;
mod pq_migration;
mod providers;
mod reach;
mod recovery;
mod relays;
mod remote_topology;
mod remotes;
mod session;
mod tree;
mod visuals;
mod window;
mod work;

pub use answers::{HalfAnswered, HalfAnsweredPage};
pub use beginning::{
    Landing, LandingRemote, LandingRemotes, LandingWaits, LandingWorkspace, WorktreeChoice,
};
pub use blocks::{AgentBlock, AgentBlockKind, agent_blocks};
pub use conversation::{
    ConversationItem, ItemKind, Tone, TurnCard, TurnOutcome, agent_message_items,
    agent_message_items_with_visuals,
};
use device::{DeviceRecord, Records};
pub use device::{LocalPhoneIdentityState, ThisDevice};
pub use drafts::{Draft, GivenBack};
pub use frame::{
    Bar, BarKind, CeilingBanner, Composer, QueuedPrompt, Review, ReviewOpens, SessionFrame,
    WatchControls, WatchList, WatchRow, WatchStart,
};
pub use intervention::{
    AnswerField, ChoiceCard, DecisionKind, DecisionOffer, GivenAnswer, Intervention,
    PendingApproval, PendingQuestion, PendingQuestionnaire,
};
use lan_discovery::LanDiscoveryController;
pub use lan_discovery::{
    BONJOUR_SERVICE_TYPE, LanDiscoveryDirective, LanDiscoveryListener, LanDiscoveryPermission,
    LanIngestReport, LanIngestStatus, LanInterface, LanInterfacePrefix, LanMatchDecision,
    LanResolvedService, LanTxtEntry, NetworkInterface, NetworkInterfaceKind, NetworkPathUpdate,
    NetworkUnsatisfiedReason,
};
use landing::Landings;
pub use landing::{BeginsIn, LandingOrigin};
use listing::Listings;
pub use listing::{
    ActiveRow, CheckoutLine, FoundRow, Listing, ScopeChoice, ScopeKind, ScopeSection,
    SettledHeading, SettledRow, Slot, Standing, UnreachableHint, UnreachableRow, UnreachableSheet,
    WithheldRow,
};
pub use mermaid::{
    MermaidDiagram, MermaidToken, MermaidTokenKind, MermaidWords, mermaid_parse_error_on_line,
    mermaid_unsupported_reason, mermaid_words, prepare_mermaid_diagram,
};
pub use models::{
    ModelOptionChoiceRow, ModelOptionControl, ModelOptionRow, ModelRow, ModelSection,
    ModelSelector, ModelSheet, ModelTile,
};
pub use network_map::{
    NetworkMapBackupObservation, NetworkMapCheckOutcome, NetworkMapConnection,
    NetworkMapConnectionObservation, NetworkMapConnectionState, NetworkMapDiscoveryBanner,
    NetworkMapDiscoveryGroup, NetworkMapDiscoveryGroupInput, NetworkMapDiscoveryMember,
    NetworkMapDiscoveryMemberInput, NetworkMapDiscoveryObservation, NetworkMapDiscoveryStanding,
    NetworkMapFreshness, NetworkMapHistoryEvent, NetworkMapListener, NetworkMapPathKind,
    NetworkMapPhone, NetworkMapProjectorHandle, NetworkMapRelayCarrier, NetworkMapSensitiveDetails,
    NetworkMapServer, NetworkMapServerObservation, NetworkMapServerStanding, NetworkMapSnapshot,
    NetworkMapWords, THIS_IPHONE_NODE_ID, network_map_words,
};
pub use network_map_remote::{
    NetworkMapAttributedAccount, NetworkMapRelatedMachine, NetworkMapRemoteAddressInput,
    NetworkMapRemoteAddressKind, NetworkMapRemoteAddressSource, NetworkMapRemoteConnection,
    NetworkMapRemoteConnectionDetails, NetworkMapRemoteConnectionInput,
    NetworkMapRemoteConnectivity, NetworkMapRemoteDetailInput, NetworkMapRemoteDetailStatus,
    NetworkMapRemoteDirection, NetworkMapRemoteInterfaceInput, NetworkMapRemoteInterfaceKind,
    NetworkMapRemoteMachine, NetworkMapRemoteObservation, NetworkMapRemoteObservationInput,
    NetworkMapRemoteObservationKind, NetworkMapRemoteRelationship,
    NetworkMapRemoteRelationshipInput, NetworkMapRemoteReportInput, NetworkMapReporterCoverage,
    NetworkMapReporterCoverageInput, NetworkMapReporterCoverageState,
    network_map_format_remote_details,
};
pub use network_sharing::{
    EffectiveSharingKind, NetworkSharingExpansionReview, NetworkSharingInfo, NetworkSharingWords,
    fake_network_sharing_expansion_review, fake_network_sharing_info,
    network_sharing_selected_count, network_sharing_words, pairing_sharing_note_for,
};
pub use notices::Notice;
pub use pairing::{
    InviteReading, OfferedWay, PairingOutcome, PreparePairingOutcome, PreparedPairing, ReadInvite,
    ScanWords, TryInstead, fake_prepared_pairing,
};
pub use picker::{WorkspacePicker, WorkspaceRow, WorkspaceSection};
use pq_identity::{BlobStoreLegacyDeleter, LazyPhoneIdentity};
pub use pq_identity::{
    LoadedPhoneIdentity, PHONE_IDENTITY_FILE, PHONE_LINGERING_AUTHORITY_WARNING, PhoneBlobStore,
    PhoneCreatedKey, PhoneCustodyError, PhoneEnclaveBridge, PhoneEnclaveError, PhoneEnclaveKey,
    PhoneIdentityCustody, PhoneIdentityRecord, PhoneKeyAlgorithm, PhoneRecoverySummary,
    PhoneStoreError, PreparedPhoneReplacement, UNKNOWN_PHONE_IDENTITY_MESSAGE,
};
use pq_migration::{PhoneLegacyMigration, PhoneMigrationOutcome};
pub use recovery::{AppSceneState, RecoveryTimings, RemoteViewingMode};
#[cfg(feature = "test-support")]
pub use recovery::{DeviceVisibility, SceneTransition, follow_packet_viewing};
use relays::Relays;
pub use relays::{DeviceLogin, LoginOffer, RelayRow, RelayRowState};
pub use remote_topology::ThinRemoteTopologyTimings;
use remotes::Remotes;
pub use remotes::{ServerRow, Servers, WayRow, WayState};
pub use session::{
    ConversationChange, ConversationListener, DetailListener, FrameListener, OpenSession,
    TreeListener, WatchAction, WorkListener,
};
pub use tree::{SubagentTree, TreeButton, TreeRow};
pub use visuals::{
    VisualAsset, VisualCapturedAsset, VisualDisplay, VisualDisplayOption, VisualDisplaySetting,
    VisualDocumentBundle, VisualErrorWords, VisualFetchError, VisualPayload, VisualPreview,
    VisualSummary, VisualWords, parse_visual_uri, prepare_visual_preview, visual_display_setting,
    visual_error_words, visual_export_filename, visual_snapshot_filename,
    visual_viewport_description, visual_words, visual_zoom_percent,
};
pub use window::ThinClientWindow;
pub use work::{
    ActivityDetail, BodyStyle, DetailSection, Fact, Tap, TurnWork, WorkItem, WorkKind, WorkRow,
};

uniffi::setup_scaffolding!();

/// How long the core gives what it waits on: its own, so a test injects
/// milliseconds.
#[derive(Clone, Copy, Debug)]
pub struct CoreTimings {
    /// How the redeemer reaches each Remote.
    pub redeemer: RedeemerTimings,
    /// How long each Relay is given to answer what a login, a join or a
    /// removal asks of it.
    pub relays: shaman_pairing::relay::RelayClientTimings,
    /// How long confirming a pairing keeps dialling while no way answers,
    /// so that allowing the local network prompt is followed by success.
    pub pairing_keeps_dialling: Duration,
    /// How long confirming a pairing waits between one dial that no way
    /// answered and the next.
    pub pairing_redial: Duration,
    /// How each Remote's readers wait between one failed attempt and the
    /// next.
    pub readers: SessionCommandTimings,
    /// How long an act waits on its Server's answer before it fails as
    /// Unreachable.
    pub act_bound: Duration,
    /// How long a Session is left alone before it settles on its own: three
    /// days, the schema's default, which a phone offers no Setting for.
    pub settle_after: Duration,
    /// How long each connection to a Remote is given to answer the check
    /// made as the app comes to the front or the network path changes,
    /// before it is given up and redialled.
    pub check_deadline: Duration,
    /// How long a Remote reached anew — as the core opens, as the app comes
    /// to the front, as its stream drops — holds its last reading without an
    /// answer before it reads Unreachable, where every way has not failed
    /// sooner.
    pub unreachable_after: Duration,
    /// Injectable per-remote recovery timings (500 ms promotion, 1 s
    /// reconnecting, 250 ms–5 s active / 2–30 s foreground idle retry
    /// schedules; ADR-0123).
    pub recovery: RecoveryTimings,
    /// Total wall-clock budget for an explicit bounded Check connectivity run
    /// (Spec #1168 Phase 1, ADR-0124; defaults to 10 s, injectable in tests).
    pub connectivity_check_deadline: Duration,
    /// How long a draft waits after its last change before it is written to
    /// the core's directory: a moment after typing stops.
    pub draft_written_after: Duration,
    /// Injectable staleness, expiry, and staggering timings for passive remote
    /// network topology subscriptions (`#1250`, `#1296`, `#1303`).
    pub remote_topology: ThinRemoteTopologyTimings,
    /// Minimum interval between routine measurement-only network map updates
    /// while Low Data Mode (`NWPath.isConstrained`) is active (`#1251`, `#1304`).
    pub low_data_measurement_min_interval: Duration,
}

impl Default for CoreTimings {
    fn default() -> Self {
        Self {
            redeemer: RedeemerTimings::default(),
            relays: shaman_pairing::relay::RelayClientTimings::default(),
            pairing_keeps_dialling: Duration::from_secs(8),
            pairing_redial: Duration::from_millis(500),
            readers: SessionCommandTimings {
                initial_recovery_backoff: Duration::from_millis(50),
                max_recovery_backoff: Duration::from_secs(5),
                attachment_fetch_timeout: Duration::from_secs(30),
                session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
            },
            act_bound: Duration::from_secs(30),
            settle_after: listing::SETTLE_AFTER,
            check_deadline: Duration::from_secs(2),
            unreachable_after: Duration::from_secs(3),
            recovery: RecoveryTimings::default(),
            connectivity_check_deadline: shaman_client_model::connectivity::CHECK_TOTAL_DEADLINE,
            draft_written_after: Duration::from_secs(1),
            remote_topology: ThinRemoteTopologyTimings::default(),
            low_data_measurement_min_interval:
                network_map::DEFAULT_LOW_DATA_MEASUREMENT_MIN_INTERVAL,
        }
    }
}

/// The device's core of a thin Client, kept in one directory: what is the
/// phone's, one however many windows it shows.
#[derive(uniffi::Object)]
pub struct ThinClient {
    /// Every act and every listener runs here, so nothing Swift calls needs
    /// a runtime of its own, and UniFFI's `tokio` feature is not used. Shut
    /// down in the background as the core goes, wherever it goes from.
    runtime: Option<Runtime>,
    inner: Arc<Inner>,
}

type PreparedPairings = HashMap<(String, String), (bool, Option<bool>)>;

/// Everything the core holds, shared by the acts running on its runtime.
pub(crate) struct Inner {
    records: Records,
    /// What the thin Client's own file holds, held to the end of each change
    /// to it, so one change never undoes another and the last asked is kept.
    record: AsyncMutex<DeviceRecord>,
    /// The Agents Sessions were most recently begun with on each Remote, by
    /// its name, as that file holds them, for every Landing to read.
    agents: watch::Sender<BTreeMap<String, Vec<AgentSelection>>>,
    identity: Arc<LazyPhoneIdentity>,
    device: watch::Sender<ThisDevice>,
    /// Redeems Invites and holds the Remotes they form, in `remotes.json`.
    redeemer: Redeemer,
    /// The Relays this phone stands at, in `relays.json`, which the
    /// redeemer dials Relay ways through.
    relays: Relays,
    /// The Relays the Invite last read offers, at which a login may be asked
    /// for before its Server is a Remote.
    invited_relays: Mutex<Vec<String>>,
    /// Invites that completed authenticated `Prepare` in this process, keyed
    /// by `(server_pin_hex, invite_token)` -> `(supports_review, serving_share)`,
    /// so un-prepared `confirm` calls never signal `network_sharing_reviewed`
    /// (#1292).
    prepared_pairings: Mutex<PreparedPairings>,
    remotes: Remotes,
    /// Where each window's Landing stands, and where the next begins.
    landings: Landings,
    /// Every Remote's Sessions, merged into the one listing each window
    /// narrows as it will.
    listing: Listings,
    /// Held through each pairing, so one pairing at a time is made.
    pairing: AsyncMutex<()>,
    /// Each composer's unsent text, kept in the directory.
    drafts: drafts::Drafts,
    /// What was half given each Questionnaire, for the core's life.
    half_answers: answers::HalfAnswers,
    /// The acts under way, which Swift holds background time for.
    acts: acts::Acts,
    /// The trees the open Sessions belong to, each read once.
    trees: tree::Trees,
    /// Every window the core has handed out, while it lives.
    windows: Mutex<Vec<Weak<window::Window>>>,
    /// How many windows the core has handed out.
    windows_made: std::sync::atomic::AtomicU64,
    /// Each Pairing that ended while no window lived, for a window whose
    /// scene kept its Landing there to say.
    ended_unclaimed: Mutex<Vec<EndedUnclaimed>>,
    /// Coordinates Swift's single shared foreground Bonjour browser with
    /// Rust's private secret matching, validation, and candidate scheduling.
    lan_discovery: LanDiscoveryController,
    /// Device-wide scene state, foreground/background, Low Data Mode, and
    /// visible session origin tracker across windows (ADR-0123).
    visibility: Arc<recovery::DeviceVisibility>,
    /// Shared device-wide passive network map observations across all windows
    /// (Spec #1276 Phase 4, #1301).
    network_map: network_map::NetworkMapTracker,
    /// Shared device-wide remote topology subscription hub (ONE subscription
    /// per authorised reporter over existing connections only, purged when the
    /// last foreground map leaves or the app backgrounds; #1250, #1251, #1303).
    remote_topology: Arc<remote_topology::ThinRemoteTopologyHub>,
    timings: CoreTimings,
}

/// Local, device-wide trace, deliberately separate from redacted history.
#[uniffi::export]
pub fn traversal_diagnostics() -> String {
    shaman_pairing::traversal::history()
}

#[uniffi::export]
impl ThinClient {
    /// The core kept in `directory`, made where it is absent, proving this
    /// phone by its post-quantum Secure Enclave identity managed through
    /// `enclave` and `store`.
    ///
    /// Automatically retires pre-break legacy P-256 state before any new
    /// identity use (keeping the device name, clearing legacy remote state and
    /// drafts, and deleting `legacy_keychain_account` best-effort), defers
    /// creating a brand-new Secure Enclave identity until first use, and
    /// refuses damaged saved identities without discarding existing records.
    #[uniffi::constructor]
    pub fn open(
        directory: String,
        enclave: Arc<dyn PhoneEnclaveBridge>,
        store: Arc<dyn PhoneBlobStore>,
        legacy_keychain_account: Option<String>,
    ) -> Result<Arc<Self>, OpenError> {
        Self::open_with(
            directory,
            enclave,
            store,
            legacy_keychain_account,
            CoreTimings::default(),
        )
    }

    /// The custody coordinator for this phone's post-quantum identity, usable
    /// for guarded explicit recovery.
    pub fn identity_custody(&self) -> Arc<PhoneIdentityCustody> {
        self.inner.identity.custody().clone()
    }

    /// A window of the app, a Client of its own over this core: its Landing
    /// begins where one was last stood by choice, in any window, saying what
    /// the Landing's draft kept says, its listing ranges over all Workspaces,
    /// and it says for itself every notice there is to say; or, handed `kept`,
    /// what its scene kept of its Landing, as Swift hands it back after a cold
    /// start, its Landing stands there, as
    /// [`ThinClientWindow::kept_landing`] says. Handed back, that is no choice
    /// to remember, and one whose Remote is no longer held moves nothing, so
    /// the Landing stands at the Remote last chosen that is still held, or at
    /// none; where that Remote's Pairing ended as no window lived, the window
    /// says so, and where its Landing now stands. One that stands at a Remote
    /// it and the phone are too old for each other to work across leaves it
    /// for one that can be spoken with, saying so. It lives for as long as
    /// Swift holds it.
    pub fn window(self: Arc<Self>, kept: Option<String>) -> Arc<ThinClientWindow> {
        let inner = &self.inner;
        // A beginning whose answer never came, as the app was last ended or
        // in another window, may have begun.
        let landing_note = inner
            .drafts
            .maybe_sent(beginning::LANDING_DRAFT)
            .then(|| beginning::MAYBE_BEGUN_LEFT.to_owned());
        let window = Arc::new(window::Window {
            id: inner
                .windows_made
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            landing: inner.landings.window(),
            view: inner.listing.view(),
            notices: inner.listing.notices().window(),
            landing_note: Arc::new(watch::Sender::new(landing_note)),
            workspace_query: watch::Sender::new(String::new()),
            landing_screen: std::sync::Mutex::default(),
            model_query: watch::Sender::new(String::new()),
            handed_back: kept.is_some(),
            visibility: Arc::clone(&inner.visibility),
        });
        // Handed back as it is made, so nothing that ends meanwhile finds it
        // standing elsewhere.
        if let Some(remote) = kept.and_then(|kept| inner.landings.restore(&window.landing, &kept)) {
            inner.handed_back(&window, &remote);
        }
        // Where its Remote is already known to be too old, or the app is for
        // it, it stands elsewhere from the first.
        inner.leave_one_apart(&window);
        self.runtime().spawn(landing::apart::follow(
            Arc::downgrade(inner),
            Arc::downgrade(&window),
        ));
        self.runtime().spawn(landing::finding::follow(
            inner.landings.clone(),
            Arc::downgrade(&window.landing),
            inner.listing.clone(),
            inner.timings.readers,
        ));
        {
            let mut windows = inner
                .windows
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            windows.retain(|window| window.strong_count() > 0);
            windows.push(Arc::downgrade(&window));
        }
        ThinClientWindow::new(self, window)
    }

    /// Tells `listener` what "This device" shows now, and again on every
    /// change, until the subscription is cancelled.
    pub fn watch_device(&self, listener: Arc<dyn DeviceListener>) -> Arc<Subscription> {
        self.watch(self.inner.device.subscribe(), move |device| {
            listener.changed(device);
        })
    }

    /// Tells `listener` what the Servers section of the sheet shows now, and
    /// again on every change, until the subscription is cancelled. Opening
    /// this view is strictly passive and initiates no diagnostic polling
    /// (ADR-0124, #1176); call [`Self::check_connectivity`] when the user asks
    /// to test a Remote's ways.
    pub fn watch_servers(&self, listener: Arc<dyn ServersListener>) -> Arc<Subscription> {
        self.watch(self.inner.remotes.servers(), move |servers| {
            listener.changed(servers);
        })
    }

    /// Tells `listener` what this iPhone's network map shows now, and again on
    /// every change, until the subscription is cancelled. Opening or watching
    /// the map is strictly passive: it starts no discovery, permission prompt,
    /// probe, dial, recovery, upgrade, standby, or viewing demand, and leaves
    /// every window's Landing and sessions unchanged (Spec #1276 Phase 4, #1301).
    pub fn watch_network_map(&self, listener: Arc<dyn NetworkMapListener>) -> Arc<Subscription> {
        let watcher_guard = self.inner.remote_topology.acquire_watcher();
        let sub = self.watch(self.inner.network_map.subscribe(), move |snapshot| {
            listener.changed(snapshot);
        });
        sub.set_on_cancel(Box::new(move || {
            drop(watcher_guard);
        }));
        sub
    }

    /// Reveals scoped identifying details for one currently disclosed live
    /// remote connection strictly over an existing outgoing connection
    /// (`#1298`, `#1303`). Rejects late replies if revoked, superseded, stale,
    /// backgrounded, or after the last foreground map closes.
    pub async fn network_map_remote_connection_details(
        &self,
        target_id: String,
    ) -> NetworkMapRemoteConnectionDetails {
        let hub = Arc::clone(&self.inner.remote_topology);
        match self
            .run(async move {
                let (status, detail, reporter_name) =
                    hub.reveal_connection_details(&target_id).await;
                network_map_remote::format_remote_connection_details(status, detail, &reporter_name)
            })
            .await
        {
            Ok(details) => details,
            Err(_) => network_map_remote::format_remote_connection_details(
                shaman_protocol::RemoteConnectionDetailStatus::Unavailable,
                None,
                "server",
            ),
        }
    }

    /// Materializes permitted sensitive technical network details (raw offered
    /// addresses, hostnames, relay URLs, and current receiving OS interface
    /// names) strictly on demand when the reader taps "Show network details"
    /// (`#1251`, `#1283`, `#1302`).
    pub fn network_map_sensitive_details(
        &self,
        target_id: String,
    ) -> Option<NetworkMapSensitiveDetails> {
        self.inner.network_map.sensitive_details(&target_id)
    }

    /// Formats a user-initiated redacted diagnostic summary for the selected
    /// paired server or connection using the strict `#1252` / `#1283` allowlist
    /// (excluding IP addresses, hostnames, relay URLs, interface names, machine
    /// aliases, fingerprints, traffic rates, credentials, and raw errors).
    pub fn network_map_redacted_diagnostics(
        &self,
        machine_id: String,
        connection_id: Option<String>,
    ) -> String {
        self.inner
            .network_map
            .redacted_diagnostics(&machine_id, connection_id.as_deref())
    }

    /// Runs an explicit, bounded, coalesced connectivity check for `remote`
    /// (identified by the fingerprint from [`ServerRow::remote`], or by name),
    /// updating [`Servers`] once its ways answer or time out without
    /// interfering with active work sessions (Spec #1168 Phase 1, ADR-0124).
    pub async fn check_connectivity(&self, remote: String) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move {
            let stored = inner.held_remote(&remote).ok_or_else(remotes::gone)?;
            inner
                .remotes
                .check_connectivity(
                    &stored.remote.name,
                    inner.timings.connectivity_check_deadline,
                )
                .await;
            Ok(())
        })
        .await?
    }

    /// What was last half given the Questionnaire `questionnaire` of the
    /// Session `session` names, by a sheet of it in any window, where
    /// anything was: what a sheet opening starts from.
    pub fn half_answered(&self, session: String, questionnaire: String) -> Option<HalfAnswered> {
        self.inner.half_answers.get(&session, &questionnaire)
    }

    /// Keeps `answers` as what was last half given the Questionnaire
    /// `questionnaire` of the Session `session` names, for as long as the
    /// core runs and never in its directory.
    pub fn keep_half_answered(
        &self,
        session: String,
        questionnaire: String,
        answers: HalfAnswered,
    ) {
        self.inner
            .half_answers
            .keep(&session, &questionnaire, answers);
    }

    /// Forgets what was half given the Questionnaire `questionnaire` of the
    /// Session `session` names, as it is answered, declined or waits no
    /// more.
    pub fn forget_half_answered(&self, session: String, questionnaire: String) {
        self.inner.half_answers.forget(&session, &questionnaire);
    }

    /// Tells `listener` whether any act is under way now, and again each
    /// time that changes, until the subscription is cancelled: Swift holds
    /// iOS background time only while one is.
    pub fn watch_acts(&self, listener: Arc<dyn ActsListener>) -> Arc<Subscription> {
        self.watch(self.inner.acts.busy(), move |under_way| {
            listener.changed(under_way);
        })
    }

    /// Sets the Session `session` names aside as done for now.
    pub async fn settle(&self, session: String) -> Result<(), ActError> {
        self.settling(session, true).await
    }

    /// Brings the Session `session` names back among the active.
    pub async fn unsettle(&self, session: String) -> Result<(), ActError> {
        self.settling(session, false).await
    }

    /// Reports a typed per-scene lifecycle transition from Swift's
    /// `AppFollower` (`ForegroundActive`, `ForegroundInactive`, `Background`,
    /// `Disconnected`) so Rust distinguishes transient system overlays from
    /// genuine last background departure and genuine foreground return
    /// (ADR-0123, Spec #1168 Phase 2, #1188).
    pub fn report_scene_state(&self, scene_id: String, state: AppSceneState) {
        match self.inner.visibility.report_scene_state(&scene_id, state) {
            transition @ (recovery::SceneTransition::InitialForeground
            | recovery::SceneTransition::EnteredForeground) => {
                self.inner.redeemer.set_backgrounded(false);
                let directive = self.inner.lan_discovery.on_entered_front();
                self.inner.listing.set_local_network_denied(
                    directive.permission == LanDiscoveryPermission::Denied,
                );
                if transition == recovery::SceneTransition::EnteredForeground {
                    self.inner.remote_topology.on_foreground_return();
                    self.inner.mark_network_map_refreshing();
                    self.wake_check();
                } else {
                    self.inner.remote_topology.set_backgrounded(false);
                }
            }
            recovery::SceneTransition::LeftForeground => {
                self.inner.redeemer.set_backgrounded(true);
                self.inner.remote_topology.set_backgrounded(true);
                self.inner.lan_discovery.on_left_front();
                self.inner.drafts.write_now();
                self.inner.redeemer.flush_pending_writes_sync();
                self.inner.relays.leave();
            }
            recovery::SceneTransition::NoAppTransition => {}
        }
    }

    /// Notifies the core that iOS is expiring background task time granted for
    /// in-flight acts: flushes drafts and pending records synchronously right
    /// away before iOS suspends the process (ADR-0123).
    pub fn background_time_expired(&self) {
        self.inner.drafts.write_now();
        self.inner.redeemer.flush_pending_writes_sync();
    }

    /// Hears that the app has come to the front: every Remote is checked,
    /// each connection to it asked something cheap, what answers kept and
    /// the rest redialled at once, skipping any backoff, and every stream
    /// resumes by a fresh snapshot. Each Remote holds its last state while
    /// that settles.
    pub fn came_to_front(&self) {
        self.inner.redeemer.set_backgrounded(false);
        self.inner.visibility.mark_legacy_came_to_front();
        let directive = self.inner.lan_discovery.on_entered_front();
        self.inner
            .listing
            .set_local_network_denied(directive.permission == LanDiscoveryPermission::Denied);
        self.inner.remote_topology.on_foreground_return();
        self.inner.mark_network_map_refreshing();
        self.wake_check();
    }

    /// Hears that the app has left the front. Nothing is done to its
    /// connections: a short switch away comes back to live streams, and the
    /// check on return finds whatever did not last. Every login under way is
    /// given up, as the connection it waits on cannot outlast the app being
    /// suspended. Every draft is written before it returns, so it is there
    /// however iOS ends the app.
    pub fn left_front(&self) {
        self.inner.redeemer.set_backgrounded(true);
        self.inner.remote_topology.set_backgrounded(true);
        self.inner.visibility.mark_legacy_left_front();
        self.inner.lan_discovery.on_left_front();
        self.inner.drafts.write_now();
        self.inner.redeemer.flush_pending_writes_sync();
        self.inner.relays.leave();
    }

    /// Records a system wake event (including same-address wake while in the
    /// foreground): evicts transient memory-only LAN candidates, clears
    /// standing LAN carriers, bumps `browse_generation`, resets confirmed
    /// denial to re-check permission, and checks Remotes with visible snapshot
    /// priority if foreground with a network path.
    pub fn note_system_wake(&self) -> LanDiscoveryDirective {
        let directive = self.inner.lan_discovery.on_system_wake();
        self.inner
            .listing
            .set_local_network_denied(directive.permission == LanDiscoveryPermission::Denied);
        self.inner.remote_topology.on_foreground_return();
        self.inner.mark_network_map_refreshing();
        if !self.inner.visibility.is_backgrounded() && self.inner.lan_discovery.has_network_path() {
            self.wake_check();
        }
        directive
    }

    /// Enables or disables Phase 1 LAN discovery (defaults to `true` after
    /// the coordinated cutover, #1177).
    pub fn set_lan_discovery_staged_enabled(&self, enabled: bool) -> LanDiscoveryDirective {
        self.inner.lan_discovery.set_staged_enabled(enabled)
    }

    /// Current authoritative foreground Bonjour discovery directive.
    pub fn lan_discovery_directive(&self) -> LanDiscoveryDirective {
        self.inner.lan_discovery.directive()
    }

    /// Watches authoritative foreground Bonjour discovery directives, at once
    /// and on every change, until the subscription is cancelled.
    pub fn watch_lan_discovery(
        &self,
        listener: Arc<dyn LanDiscoveryListener>,
    ) -> Arc<Subscription> {
        self.watch(self.inner.lan_discovery.watch(), move |directive| {
            listener.changed(directive);
        })
    }

    /// Matches a discovered Bonjour instance name and interface against paired
    /// Remotes' private discovery secrets in Rust BEFORE Swift invokes
    /// `DNSServiceResolve` or `DNSServiceGetAddrInfo`.
    pub fn match_lan_discovery_instance(
        &self,
        instance_name: String,
        interface_index: u32,
        interface_name: String,
        browse_generation: u64,
    ) -> LanMatchDecision {
        self.inner.lan_discovery.match_instance(
            &instance_name,
            interface_index,
            &interface_name,
            browse_generation,
        )
    }

    /// Validates, filters, and ingests one typed resolved Bonjour service
    /// produced by interface-pinned `DNSServiceResolve` +
    /// `DNSServiceGetAddrInfo` into the memory-only LAN candidate cache,
    /// scheduling bounded coalesced upgrade or suspended-listener recovery
    /// where changed.
    pub fn report_lan_discovery_resolved(&self, service: LanResolvedService) -> LanIngestReport {
        let handle = self.runtime().handle().clone();
        let inner = Arc::clone(&self.inner);
        let on_recovered: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |remote_name| {
            let inner = Arc::clone(&inner);
            handle.spawn(async move {
                let _ = inner
                    .listing
                    .try_again(&remote_name, inner.timings.check_deadline)
                    .await;
            });
        });
        let report = self.inner.lan_discovery.ingest_resolved(
            service,
            self.runtime().handle(),
            Some(on_recovered),
        );
        self.inner.refresh_network_map_preserving_freshness();
        report
    }

    /// Handles a Bonjour service removal / goodbye callback, fenced by
    /// `browse_generation`.
    pub fn report_lan_discovery_removed(
        &self,
        instance_name: String,
        interface_index: u32,
        browse_generation: u64,
    ) -> u32 {
        let removed = self.inner.lan_discovery.remove_instance(
            &instance_name,
            interface_index,
            browse_generation,
        );
        if removed > 0 {
            self.inner.refresh_network_map_preserving_freshness();
        }
        removed
    }

    /// Reports iOS local network permission state (`Unknown`, `Allowed`,
    /// `Denied`), stopping affected discovery work and offering Settings when
    /// confirmed denied while leaving other ways working.
    pub fn report_lan_discovery_permission(
        &self,
        permission: LanDiscoveryPermission,
    ) -> LanDiscoveryDirective {
        let directive = self.inner.lan_discovery.on_permission_changed(permission);
        let denied = directive.permission == LanDiscoveryPermission::Denied;
        // Bonjour confirming access at launch need not race the listing's
        // first dial. Retry when a previous denial has actually cleared.
        let changed = self.inner.listing.set_local_network_denied(denied);
        shaman_pairing::traversal_event!(
            "phone LAN permission={permission:?} restriction_changed={changed}"
        );
        if changed && !denied && !self.inner.visibility.is_backgrounded() {
            self.inner
                .listing
                .trigger_all(recovery::RecoveryTriggerKind::ConditionChanged);
        }
        self.inner.refresh_network_map_preserving_freshness();
        directive
    }

    /// Logs in at the Relay `relay` names, which a Remote of this phone's,
    /// or the Invite last read, offers: tells `listener` how the login stands
    /// until it ends — the code and the address to open, then done or
    /// failed. Cancelling the subscription first gives the login up, as
    /// leaving the front does. Once the Relay confirms it, every Remote is
    /// tried again at once.
    pub fn log_in_at_relay(
        &self,
        relay: String,
        listener: Arc<dyn DeviceLoginListener>,
    ) -> Arc<Subscription> {
        let offered = shaman_protocol::holdable_relay_address(&relay)
            .is_some_and(|address| self.inner.offers_relay(&address));
        if !offered {
            listener.changed(DeviceLogin::Failed {
                title: format!("Log in at {}", relays::shown(&relay)),
                message: "This phone logs in only at a relay one of its servers offers".to_owned(),
                again: "Try again".to_owned(),
            });
            return Subscription::of(self.runtime().spawn(async {}));
        }
        let inner = self.inner.clone();
        let tell = listener.clone();
        self.inner.relays.log_in(
            self.runtime().handle(),
            relay,
            move |login| tell.changed(login),
            move || {
                let asked = inner.clone();
                tokio::spawn(async move {
                    // Expire prior connectivity check results when a relay
                    // login completes without firing automatic diagnostic
                    // probes (ADR-0124).
                    asked.remotes.forget_all_ways();
                    asked.remotes.refresh();
                    asked
                        .listing
                        .trigger_all(recovery::RecoveryTriggerKind::ConditionChanged);
                    asked.listing.check(asked.timings.check_deadline).await;
                });
            },
        )
    }

    /// Removes the Relay entry a row of the Relays section hands back,
    /// giving up this phone's Login there: the Relay is asked to forget it,
    /// and one that does not answer is forgotten here all the same.
    pub async fn remove_relay(&self, relay: String) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move {
            inner.relays.remove(&relay).await?;
            // Expire prior check results without launching automatic probes.
            inner.remotes.forget_all_ways();
            inner.remotes.refresh();
            Ok(())
        })
        .await?
    }

    /// Renames the Remote a row of the Servers section hands back to `name`,
    /// as the shared rule for a Remote's name allows and no other Remote
    /// holds, refusing one it would not with why. Its Pairing stands as it
    /// was, and what was remembered for it goes with the name; the Server
    /// never hears what this phone calls it.
    pub async fn rename_remote(&self, remote: String, name: String) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move { inner.rename_remote(&remote, name.trim()).await })
            .await?
    }

    /// Builds the expansion review for enabling connection sharing on one or
    /// more paired servers identified by `remotes` (fingerprints or names).
    /// Purely local: never dials or fetches another machine's reader list
    /// (#1274, #1294).
    pub fn review_network_sharing_expansion(
        &self,
        remotes: Vec<String>,
    ) -> NetworkSharingExpansionReview {
        let held = self.inner.remotes.held();
        network_sharing::review_expansion(&held, &remotes)
    }

    /// Sets this phone's local network sharing choice for `remote` (by
    /// fingerprint or name). Persists immediately offline without dialling,
    /// without adding viewing demand, and without resuming a paused server;
    /// if an authenticated connection is already open, synchronises over the
    /// existing standing carrier (#1274, #1291, #1294).
    pub async fn set_network_sharing(&self, remote: String, share: bool) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move {
            let stored = inner.held_remote(&remote).ok_or_else(remotes::gone)?;
            inner
                .redeemer
                .set_remote_network_sharing(&stored.remote.name, share)
                .map_err(|failure| ActError::Refused {
                    message: failure.message,
                })?;
            inner.remotes.refresh();
            Ok(())
        })
        .await?
    }

    /// Applies this phone's local network sharing choice in bulk across
    /// `remotes` (fingerprints or names). When `share` is `true`, skips
    /// paused servers, servers that need an update, and servers already
    /// sharing locally. When `share` is `false`, withdraws immediately without
    /// confirmation for every selected server currently sharing locally. Never
    /// dials, never resumes paused servers, and never adds viewing demand
    /// (#1274, #1294).
    pub async fn set_network_sharing_bulk(
        &self,
        remotes: Vec<String>,
        share: bool,
    ) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move {
            let held = inner.remotes.held();
            let mut seen = std::collections::HashSet::new();
            for key in remotes {
                let Some(stored) = held
                    .iter()
                    .find(|s| s.remote.fingerprint == key || s.remote.name == key)
                else {
                    continue;
                };
                if !seen.insert(stored.remote.fingerprint.clone()) {
                    continue;
                }
                let info = NetworkSharingInfo::of(&stored.remote);
                let apply = if share {
                    info.eligible_for_bulk_enable
                } else {
                    info.local_share
                };
                if !apply {
                    continue;
                }
                inner
                    .redeemer
                    .set_remote_network_sharing(&stored.remote.name, share)
                    .map_err(|failure| ActError::Refused {
                        message: failure.message,
                    })?;
            }
            inner.remotes.refresh();
            Ok(())
        })
        .await?
    }

    /// Removes the Remote a row of the Servers section hands back, ending
    /// its Pairing: the Remote is asked to withdraw this phone's Peer, and
    /// one that does not answer within a moment is forgotten here all the
    /// same, which is said. Its drafts and what was remembered for it go
    /// with it, and each window's Landing that stood there moves to the
    /// Remote last chosen that is still held, or to none, saying so in that
    /// window.
    pub async fn remove_remote(&self, remote: String) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move { inner.remove_remote(&remote).await })
            .await?
    }

    /// Hears a typed network path or VPN change from `NWPathMonitor`, even
    /// while connectivity stays satisfied: fences stale generations, ignores
    /// identical consecutive snapshots, updates Low Data Mode on constraint
    /// changes, evicts transient LAN candidates and bumps `browse_generation`
    /// on meaningful route/interface/family/VPN changes, pauses dials on lost
    /// connectivity, and triggers coalesced foreground recovery when a path is
    /// present (never launching background probes).
    pub fn network_path_updated(&self, update: NetworkPathUpdate) {
        use recovery::{PathChange, RecoveryTriggerKind};
        let (change, directive) = self.inner.lan_discovery.on_network_path_updated(update);
        match change {
            PathChange::IgnoredStale | PathChange::NoOp => {}
            PathChange::ConstraintsOnly { low_data_mode } => {
                self.inner.visibility.set_low_data_mode(low_data_mode);
                self.inner.set_network_map_low_data_mode(low_data_mode);
            }
            PathChange::ConnectivityLost {
                low_data_mode,
                local_network_denied,
                ..
            } => {
                self.inner.visibility.set_low_data_mode(low_data_mode);
                self.inner.set_network_map_low_data_mode(low_data_mode);
                if local_network_denied {
                    self.inner.listing.set_local_network_denied(true);
                }
                self.inner.remotes.forget_all_ways();
                self.inner.remotes.refresh();
                self.inner.listing.network_path(false);
                self.inner.remote_topology.notify_changed();
                self.inner.mark_network_map_refreshing();
            }
            PathChange::ConnectivityRestored { low_data_mode, .. } => {
                self.inner.visibility.set_low_data_mode(low_data_mode);
                self.inner.set_network_map_low_data_mode(low_data_mode);
                self.inner.remotes.forget_all_ways();
                self.inner.remotes.refresh();
                self.inner.listing.network_path(true);
                self.inner.remote_topology.notify_changed();
                self.inner.mark_network_map_refreshing();
                if !self.inner.visibility.is_backgrounded() {
                    self.inner
                        .listing
                        .trigger_all(RecoveryTriggerKind::ConnectivityRestored);
                }
            }
            PathChange::RouteChanged {
                is_initial,
                low_data_mode,
                local_network_denied,
                ..
            } => {
                self.inner.visibility.set_low_data_mode(low_data_mode);
                self.inner.set_network_map_low_data_mode(low_data_mode);
                self.inner.listing.set_local_network_denied(
                    directive.permission == LanDiscoveryPermission::Denied || local_network_denied,
                );
                self.inner.remotes.forget_all_ways();
                self.inner.remotes.refresh();
                self.inner.listing.network_path(true);
                self.inner.remote_topology.notify_changed();
                if !is_initial {
                    self.inner.mark_network_map_refreshing();
                } else {
                    self.inner.refresh_network_map_preserving_freshness();
                }
                if !self.inner.visibility.is_backgrounded() {
                    self.inner.listing.route_changed(is_initial);
                }
            }
        }
    }

    /// Tries the Remote `remote` names again, as an Unreachable Remote's
    /// row offers, answering once it answers, or failing as Unreachable
    /// where it still does not.
    pub async fn try_again(&self, remote: String) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.act(async move {
            inner
                .listing
                .try_again(&remote, inner.timings.check_deadline)
                .await
        })
        .await
    }

    /// Renames this device to `name`, as the Serving side would keep it,
    /// refusing a name it would not, with why.
    pub async fn rename_device(&self, name: String) -> Result<(), ActError> {
        let name = shaman_pairing::shown_peer_name(&name).map_err(|refusal| ActError::Invalid {
            message: refusal.to_string(),
        })?;
        let inner = self.inner.clone();
        self.run(async move { inner.change_record(move |record| record.name = name).await })
            .await?
    }

    /// Persists how published HTML visuals are displayed on this device inside
    /// the core's directory (never `UserDefaults`), updating every open window
    /// watching [`ThisDevice`].
    pub async fn set_visual_display(&self, display: VisualDisplay) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move {
            inner
                .change_record(move |record| record.visual_display = display)
                .await
        })
        .await?
    }

    /// Says no more that this phone must pair again.
    pub async fn dismiss_pair_again(&self) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.run(async move {
            inner
                .change_record(|record| record.pair_again = false)
                .await
        })
        .await?
    }

    /// What the screen where pairing begins says to do.
    pub fn pairing_prompt(&self) -> String {
        pairing::PROMPT.to_owned()
    }

    /// What the scanner's screen and the offer to scan say, of which the app
    /// shows whichever the camera calls for.
    pub fn scan_words(&self) -> ScanWords {
        pairing::ScanWords::new()
    }

    /// Whether `text`, as a scanner read it, is an Invite, by its form alone:
    /// the scanner stops at the first that is and goes on to the
    /// confirmation screen, which says what is wrong with a malformed one or
    /// one from a newer Shaman, and passes over anything else.
    pub fn is_invite(&self, text: String) -> bool {
        shaman_pairing::has_invite_form(&text)
    }

    /// Reads `invite` for the confirmation screen, dialling nothing.
    pub fn read_invite(&self, invite: String) -> InviteReading {
        pairing::read(&self.inner, &invite)
    }
}

impl ThinClient {
    /// [`Self::open`], waiting on what it waits as `timings` say.
    pub fn open_with(
        directory: String,
        enclave: Arc<dyn PhoneEnclaveBridge>,
        store: Arc<dyn PhoneBlobStore>,
        legacy_keychain_account: Option<String>,
        timings: CoreTimings,
    ) -> Result<Arc<Self>, OpenError> {
        Self::open_speaking(
            directory,
            enclave,
            store,
            legacy_keychain_account,
            timings,
            PairingProtocol::CURRENT,
        )
    }

    /// Installs or clears the optional direct QUIC / HTTP/3 dialer for
    /// release-candidate testing before general direct HTTP/3 activation
    /// (#1189, #1190).
    pub fn set_direct_quic_dialer(
        &self,
        dialer: Option<Arc<dyn shaman_pairing::DirectQuicDialer>>,
    ) {
        self.inner.redeemer.set_direct_quic_dialer(dialer);
    }

    /// Shared in-memory per-network / per-destination UDP suppression table
    /// owned by this thin client's [`Redeemer`].
    pub fn udp_suppression(&self) -> Arc<shaman_pairing::UdpSuppressionTable> {
        Arc::clone(self.inner.redeemer.udp_suppression())
    }

    /// [`Self::open_with`], speaking `protocol` to every Server: stating its
    /// version, and working with one at or above its floor. Injectable, so a
    /// test can stand the phone at any release.
    pub fn open_speaking(
        directory: String,
        enclave: Arc<dyn PhoneEnclaveBridge>,
        store: Arc<dyn PhoneBlobStore>,
        legacy_keychain_account: Option<String>,
        timings: CoreTimings,
        protocol: PairingProtocol,
    ) -> Result<Arc<Self>, OpenError> {
        shaman_pairing::traversal::enable_history();
        let dir = PathBuf::from(&directory);
        let migration = PhoneLegacyMigration::new(
            dir.clone(),
            legacy_keychain_account,
            Arc::new(BlobStoreLegacyDeleter(store.clone())),
        )
        .run()
        .map_err(|err| OpenError::Failed {
            message: err.to_string(),
        })?;
        match migration {
            PhoneMigrationOutcome::NoActionNeeded
            | PhoneMigrationOutcome::AlreadyCurrent { .. }
            | PhoneMigrationOutcome::Retired(_) => {}
            PhoneMigrationOutcome::RefusedUnknownFuture { detail } => {
                return Err(OpenError::Failed { message: detail });
            }
            PhoneMigrationOutcome::RefusedDamaged { detail } => {
                // Distinguish unreadable `thin-client.json` from a damaged
                // identity record so corrupt records report Failed while a
                // damaged identity offers guarded recovery without discarding
                // existing pairings or drafts.
                let records = Records::open(dir.clone()).map_err(OpenError::from)?;
                records.read().map_err(OpenError::from)?;
                return Err(OpenError::KeyRefused { message: detail });
            }
        }

        let records = Records::open(dir).map_err(OpenError::from)?;
        let record = records.read().map_err(OpenError::from)?;
        let custody = PhoneIdentityCustody::new(directory, enclave, store);
        let initial = if records.directory().join(PHONE_IDENTITY_FILE).exists() {
            match custody.load_existing() {
                Ok(loaded) => Some(loaded),
                Err(PhoneCustodyError::PermanentLoss { message }) => {
                    return Err(OpenError::KeyRefused { message });
                }
                Err(err) => {
                    return Err(OpenError::Failed {
                        message: err.to_string(),
                    });
                }
            }
        } else {
            None
        };
        let identity = Arc::new(LazyPhoneIdentity::new(custody, initial));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("shaman-core")
            .enable_all()
            .build()
            .map_err(|error| OpenError::from(anyhow::Error::from(error)))?;
        let redeemer = Redeemer::new(
            records.directory(),
            protocol,
            identity.clone(),
            timings.redeemer,
        )
        .map_err(OpenError::from)?
        .with_wsl_transport(Arc::new(shaman_pairing::UnsupportedWslTransport))
        .with_direct_quic_dialer(Arc::new(shaman_quic::DirectH3Dialer::default()));
        let (device, _) = watch::channel(ThisDevice::of(&record, records.directory(), protocol));
        let relays = Relays::open(
            records.directory(),
            identity.clone(),
            device.subscribe(),
            timings.relays,
            runtime.handle(),
        )
        .map_err(OpenError::from)?;
        redeemer.reach_relays_through(relays.ways());
        // A pairing the app was ended in the middle of keeps nothing, kept
        // so or not.
        redeemer.drop_uncommitted();
        let drafts = drafts::Drafts::open(
            records.directory(),
            timings.draft_written_after,
            runtime.handle(),
        );
        let landings = Landings::new(redeemer.clone(), record.landing.clone());
        let remotes = Remotes::new(redeemer.clone(), relays.clone(), landings.clone());
        let visibility = Arc::new(recovery::DeviceVisibility::new());
        let mut recovery_timings = timings.recovery;
        recovery_timings.check_deadline = timings.check_deadline;
        let listing = Listings::new(
            runtime.handle().clone(),
            redeemer.clone(),
            relays.clone(),
            timings.readers,
            timings.settle_after,
            timings.unreachable_after,
            drafts.clone(),
            Arc::clone(&visibility),
            recovery_timings,
        );
        listing.follow(&remotes.held());
        let trees = tree::Trees::new(runtime.handle().clone(), listing.notices());
        let lan_discovery = LanDiscoveryController::new(redeemer.clone());
        let remote_topology = Arc::new(remote_topology::ThinRemoteTopologyHub::new(
            redeemer.clone(),
            remotes.clone(),
            runtime.handle().clone(),
            timings.remote_topology,
        ));
        let inner = Arc::new(Inner {
            records,
            agents: watch::Sender::new(record.agents.clone()),
            record: AsyncMutex::new(record),
            identity,
            device,
            redeemer,
            relays,
            invited_relays: Mutex::default(),
            prepared_pairings: Mutex::default(),
            remotes,
            landings,
            listing,
            pairing: AsyncMutex::new(()),
            acts: {
                let drafts = drafts.clone();
                acts::Acts::settling_with(move || drafts.write_now())
            },
            drafts,
            half_answers: answers::HalfAnswers::default(),
            trees,
            windows: Mutex::default(),
            windows_made: std::sync::atomic::AtomicU64::new(0),
            ended_unclaimed: Mutex::default(),
            lan_discovery,
            visibility,
            network_map: network_map::NetworkMapTracker::new(
                timings.low_data_measurement_min_interval,
            ),
            remote_topology,
            timings,
        });
        inner.refresh_network_map();
        {
            let weak = Arc::downgrade(&inner);
            let handle = runtime.handle().clone();
            inner.identity.set_on_loaded(Arc::new(move || {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if let Ok(record) = inner.record.try_lock() {
                    inner.device.send_replace(ThisDevice::of(
                        &record,
                        inner.records.directory(),
                        inner.redeemer.protocol(),
                    ));
                } else {
                    handle.spawn(async move {
                        let record = inner.record.lock().await;
                        inner.device.send_replace(ThisDevice::of(
                            &record,
                            inner.records.directory(),
                            inner.redeemer.protocol(),
                        ));
                    });
                }
            }));
        }
        // Opening the core is strictly passive with respect to diagnostic way
        // checks (ADR-0124, #1176): no unsolicited per-way probing runs at
        // startup.
        // A Remote that refuses this phone's key has ended the Pairing on its
        // side, and is forgotten here too.
        let (ended, mut endings) = tokio::sync::mpsc::unbounded_channel();
        inner.redeemer.attach(Arc::new(remotes::Endings::new(
            ended,
            inner.listing.downgrade(),
        )));
        let forgetting = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while let Some((name, generation)) = endings.recv().await {
                let Some(inner) = forgetting.upgrade() else {
                    return;
                };
                inner.pairing_ended(&name, generation).await;
            }
        });
        // Whatever shows how this phone stands at a Relay shows it again as
        // that changes: a login done, a Login refused, an entry removed.
        let mut relays_changed = inner.relays.changes();
        let shown = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while relays_changed.changed().await.is_ok() {
                let Some(inner) = shown.upgrade() else {
                    return;
                };
                inner.remotes.refresh();
                inner.listing.records_changed();
            }
        });
        // Whatever shows what a Remote lets this phone do, or its ways, shows
        // them again as what it tells of either changes them: a Relay turned
        // on reads as this phone stands there, and is asked whether it
        // answers; one turned off goes, and is dialled no more.
        let mut told = inner.redeemer.told_changes();
        let mut seen = told_ways(&inner.remotes.held());
        let shown = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while told.changed().await.is_ok() {
                let Some(inner) = shown.upgrade() else {
                    return;
                };
                let now = told_ways(&inner.remotes.held());
                inner.remotes.refresh();
                inner.listing.records_changed();
                for (name, (generation, ways)) in &now {
                    if seen.get(name).is_some_and(|(prior_gen, prior_ways)| {
                        prior_gen == generation && prior_ways != ways
                    }) {
                        // Expire prior check results when an existing Remote's
                        // ways change rather than running automatic probes
                        // (ADR-0124).
                        inner.remotes.forget_ways(name);
                    }
                }
                inner.remotes.refresh();
                seen = now;
            }
        });
        // Refresh `Servers` whenever `Redeemer` persists a Remote record change
        // (such as a network sharing acknowledgement or remote sharing choice
        // synced over a standing carrier).
        let mut listing_changed = inner.redeemer.listing_changes();
        let shown = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while listing_changed.changed().await.is_ok() {
                let Some(inner) = shown.upgrade() else {
                    return;
                };
                inner.remotes.refresh();
                inner.remote_topology.notify_changed();
                inner.refresh_network_map_preserving_freshness();
            }
        });
        // Refresh passive connection details and redacted history in `Servers`
        // whenever a real transport transition or connection replacement lands.
        let mut connectivity_changed = inner.redeemer.connectivity_changes();
        let shown = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while connectivity_changed.changed().await.is_ok() {
                let Some(inner) = shown.upgrade() else {
                    return;
                };
                let seq = *connectivity_changed.borrow();
                inner.remotes.refresh();
                inner.remote_topology.notify_changed();
                inner.refresh_network_map_on_connectivity_change(seq);
            }
        });
        // Refresh the passive network map whenever the paired Servers list
        // changes (pair, rename, remove, access change, or way update).
        let mut servers_changed = inner.remotes.servers();
        let shown = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while servers_changed.changed().await.is_ok() {
                let Some(inner) = shown.upgrade() else {
                    return;
                };
                inner.remote_topology.notify_changed();
                inner.refresh_network_map_preserving_freshness();
            }
        });
        // Refresh the passive network map whenever authorised remote topology
        // reports or coverage change.
        let mut remote_topology_changed = inner.remote_topology.subscribe();
        let shown = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while remote_topology_changed.changed().await.is_ok() {
                let Some(inner) = shown.upgrade() else {
                    return;
                };
                inner.refresh_network_map_preserving_freshness();
            }
        });
        // Flush deferred Low Data Mode routine measurement snapshots once
        // `low_data_measurement_min_interval` elapses so deferred readings are
        // never dropped permanently (`#1251`, `#1304`).
        let deferred_notify = inner.network_map.deferred_notify();
        let inner_weak = Arc::downgrade(&inner);
        runtime.spawn(async move {
            loop {
                let deadline = {
                    let Some(inner) = inner_weak.upgrade() else {
                        return;
                    };
                    inner.network_map.deferred_deadline()
                };
                match deadline {
                    Some(at) => {
                        tokio::select! {
                            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(at)) => {
                                let Some(inner) = inner_weak.upgrade() else {
                                    return;
                                };
                                inner.network_map.flush_deferred_at(std::time::Instant::now());
                            }
                            _ = deferred_notify.notified() => {}
                        }
                    }
                    None => {
                        deferred_notify.notified().await;
                    }
                }
            }
        });
        // Refresh the passive network map whenever reachability or server
        // listings change (e.g. a server becomes unreachable or needs an
        // update). Never clear `Refreshing` back to `Fresh` on a listing
        // re-render alone; wait for fresh post-wake transport evidence.
        let mut listing_moved = inner.listing.moved();
        let shown = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while listing_moved.changed().await.is_ok() {
                let Some(inner) = shown.upgrade() else {
                    return;
                };
                inner.refresh_network_map_preserving_freshness();
            }
        });
        // Keep passive LAN discovery status and permission remedy in `Servers`
        // synchronized with `LanDiscoveryDirective` without ever leaking
        // secrets or listing unpaired devices.
        {
            let initial = inner.lan_discovery.directive();
            inner.remotes.set_discovery_state(discovery_state(
                &initial,
                inner.lan_discovery.is_staged_enabled(),
            ));
            let mut directives = inner.lan_discovery.watch();
            let sync_inner = Arc::downgrade(&inner);
            runtime.spawn(async move {
                while directives.changed().await.is_ok() {
                    let Some(inner) = sync_inner.upgrade() else {
                        return;
                    };
                    let directive = directives.borrow().clone();
                    inner.remotes.set_discovery_state(discovery_state(
                        &directive,
                        inner.lan_discovery.is_staged_enabled(),
                    ));
                }
            });
        }
        // Recompute LAN discovery browsing eligibility whenever paired Remotes
        // or their private discovery secrets change.
        let mut discovery_eligibility = inner.redeemer.subscribe_discovery_eligibility();
        let discovery_watcher = Arc::downgrade(&inner);
        runtime.spawn(async move {
            while discovery_eligibility.changed().await.is_ok() {
                let Some(inner) = discovery_watcher.upgrade() else {
                    return;
                };
                let _ = inner.lan_discovery.on_eligibility_changed();
            }
        });
        Ok(Arc::new(Self {
            runtime: Some(runtime),
            inner,
        }))
    }

    /// What proves this phone to the Servers it pairs with, creating the
    /// Secure Enclave identity on first use if absent.
    pub fn identity(&self) -> Result<IdentityMaterial, PhoneCustodyError> {
        self.inner
            .identity
            .ensure_loaded()
            .map(|loaded| IdentityMaterial::new(loaded.signer().clone()))
    }

    /// How an open Session waits between attempts to read it.
    fn pacing(&self) -> session::Pacing {
        session::Pacing {
            initial_backoff: self.inner.timings.readers.initial_recovery_backoff,
            max_backoff: self.inner.timings.readers.max_recovery_backoff,
        }
    }

    /// What the core hands each Session `window` opens for its acts.
    fn asked(&self, window: &window::Window) -> session::Asked {
        let pacing = self.pacing();
        session::Asked {
            drafts: self.inner.drafts.clone(),
            half_answers: self.inner.half_answers.clone(),
            acts: self.inner.acts.clone(),
            asking: acts::Asking {
                initial_backoff: pacing.initial_backoff,
                max_backoff: pacing.max_backoff,
                bound: self.inner.timings.act_bound,
                // Every way's dial, the last begun after its head start.
                dialling: self.inner.timings.redeemer.direct_head_start
                    + self.inner.timings.redeemer.handshake_timeout * 2,
            },
            trees: self.inner.trees.clone(),
            landing_note: window.landing_note.clone(),
            notices: window.notices.clone(),
        }
    }

    /// Runs wake / genuine-return recovery with visible-session priority in
    /// the background.
    fn wake_check(&self) {
        let inner = self.inner.clone();
        self.runtime().spawn(async move {
            inner
                .listing
                .wake_with_priority(inner.timings.check_deadline)
                .await;
        });
    }

    /// Current viewing mode for the Remote identified by `remote_fingerprint`
    /// across all live windows (Rust inspection helper for tests).
    pub fn viewing_mode(&self, remote_fingerprint: &str) -> RemoteViewingMode {
        self.inner.visibility.viewing_mode(remote_fingerprint)
    }

    /// Whether Low Data Mode (`is_constrained`) is currently active.
    pub fn is_low_data_mode(&self) -> bool {
        self.inner.visibility.is_low_data_mode()
    }

    /// Whether standby backup preparation is currently eligible for Remote
    /// `remote_name` under ADR-0123 viewing, foreground, and Low Data Mode
    /// policy.
    pub fn is_standby_eligible(&self, remote_name: &str) -> bool {
        let Some(fingerprint) = self.inner.listing.fingerprint(remote_name) else {
            return false;
        };
        let active = self
            .inner
            .visibility
            .wants_backup(&fingerprint, self.inner.lan_discovery.has_network_path());
        self.inner.redeemer.is_standby_eligible(remote_name, active)
    }

    fn runtime(&self) -> &Runtime {
        self.runtime
            .as_ref()
            .expect("the runtime stands until the core goes")
    }

    async fn settling(&self, session: String, settled: bool) -> Result<(), ActError> {
        let inner = self.inner.clone();
        self.act(async move { inner.listing.settle(&session, settled).await })
            .await
    }

    /// Runs `act`, which asks a Server, on the core's runtime, failing it as
    /// Unreachable where no answer came within an act's bound.
    async fn act(
        &self,
        act: impl Future<Output = Result<(), ActError>> + Send + 'static,
    ) -> Result<(), ActError> {
        let bound = self.inner.timings.act_bound;
        let under_way = self.inner.acts.begin();
        self.run(async move {
            let _under_way = under_way;
            tokio::time::timeout(bound, act).await.unwrap_or_else(|_| {
                Err(ActError::Unreachable {
                    message: "The server did not answer in time".to_owned(),
                })
            })
        })
        .await?
    }

    /// Runs `act` on the core's runtime, to its end.
    async fn run<T: Send + 'static>(
        &self,
        act: impl Future<Output = T> + Send + 'static,
    ) -> Result<T, ActError> {
        self.runtime()
            .spawn(act)
            .await
            .map_err(|error| ActError::failed(anyhow::Error::from(error)))
    }

    /// Tells `tell` what `model` holds now, and again on every change, until
    /// the subscription is cancelled.
    fn watch<T: Clone + Send + Sync + 'static>(
        &self,
        model: watch::Receiver<T>,
        tell: impl Fn(T) + Send + 'static,
    ) -> Arc<Subscription> {
        watching(self.runtime().handle(), model, tell)
    }
}

/// Tells `tell`, on `runtime`, what `model` holds now, and again on every
/// change, until the subscription is cancelled or the model goes.
pub(crate) fn watching<T: Clone + Send + Sync + 'static>(
    runtime: &tokio::runtime::Handle,
    model: watch::Receiver<T>,
    tell: impl Fn(T) + Send + 'static,
) -> Arc<Subscription> {
    Subscription::of(runtime.spawn(telling(model, tell)))
}

/// Tells `tell` what `model` holds now, and again on every change, until the
/// model goes.
async fn telling<T: Clone>(mut model: watch::Receiver<T>, tell: impl Fn(T)) {
    loop {
        let current = model.borrow_and_update().clone();
        tell(current);
        if model.changed().await.is_err() {
            break;
        }
    }
}

impl Drop for ThinClient {
    fn drop(&mut self) {
        self.inner.relays.shutdown();
        self.inner.redeemer.shutdown_sync();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Passive LAN discovery state for [`Servers`], derived strictly from local
/// controller state without leaking secrets or making UDP claims.
fn discovery_state(
    directive: &LanDiscoveryDirective,
    staged_enabled: bool,
) -> shaman_client_model::connectivity::BrowsingDiscoveryState {
    use shaman_client_model::connectivity::BrowsingDiscoveryState;
    match directive.permission {
        LanDiscoveryPermission::Denied => BrowsingDiscoveryState::PermissionDenied,
        _ if directive.should_browse => BrowsingDiscoveryState::Browsing,
        _ if !staged_enabled => BrowsingDiscoveryState::StagedOff,
        _ => BrowsingDiscoveryState::Idle,
    }
}

/// The ways of each Remote of `held`, by its name.
fn told_ways(
    held: &[shaman_pairing::StoredRemote],
) -> HashMap<String, (u64, Vec<shaman_protocol::Way>)> {
    held.iter()
        .map(|stored| {
            (
                stored.remote.name.clone(),
                (stored.generation, stored.remote.ways.clone()),
            )
        })
        .collect()
}

impl Inner {
    /// Collects current passive server projection inputs from stored pairings,
    /// passive reachability state, and recorded connectivity snapshots without
    /// initiating any network work.
    fn network_map_inputs(&self) -> Vec<network_map::ServerProjectionInput> {
        self.remotes
            .held()
            .into_iter()
            .map(|stored| {
                let (access_label, access_category, access_paused, access_remedy) =
                    network_map::remote_access_fields(&stored.remote);
                let (unreachable, needs_update_note) =
                    self.listing.remote_reach_state(&stored.remote.fingerprint);
                let offered_way_categories = stored
                    .remote
                    .ways
                    .iter()
                    .map(shaman_client_model::connectivity::OfferedWayCategory::from_way)
                    .collect();
                let raw_offered_ways = stored
                    .remote
                    .ways
                    .iter()
                    .map(network_map::format_offered_way)
                    .collect();
                let snapshot = self.redeemer.connectivity_snapshot(&stored.remote.name);
                let check_standing = self
                    .remotes
                    .explicit_check_standing(&stored.remote.name, &snapshot);
                network_map::ServerProjectionInput {
                    fingerprint: stored.remote.fingerprint,
                    remote_name: stored.remote.name,
                    access_label,
                    access_category,
                    access_paused,
                    access_remedy,
                    unreachable,
                    needs_update_note,
                    offered_way_categories,
                    raw_offered_ways,
                    check_standing,
                    diagnostic_note_override: None,
                    snapshot,
                }
            })
            .collect()
    }

    fn network_map_discovery(
        &self,
    ) -> (
        shaman_protocol::LocalDiscoverySnapshot,
        NetworkMapDiscoveryStanding,
    ) {
        let directive = self.lan_discovery.directive();
        let standing = match directive.permission {
            LanDiscoveryPermission::Denied => NetworkMapDiscoveryStanding::Denied,
            LanDiscoveryPermission::Allowed => {
                if directive.should_browse {
                    NetworkMapDiscoveryStanding::Active
                } else {
                    NetworkMapDiscoveryStanding::Idle
                }
            }
            LanDiscoveryPermission::Unknown => {
                if !self.lan_discovery.has_network_path() {
                    NetworkMapDiscoveryStanding::Unavailable
                } else if directive.should_browse {
                    NetworkMapDiscoveryStanding::Active
                } else {
                    NetworkMapDiscoveryStanding::Idle
                }
            }
        };
        let snapshot = self.redeemer.local_discovery_snapshot();
        (snapshot, standing)
    }

    fn local_phone_fingerprint(&self) -> String {
        let fp = self.device.borrow().fingerprint.clone();
        if fp.is_empty() {
            THIS_IPHONE_NODE_ID.to_owned()
        } else {
            fp
        }
    }

    /// Publishes an initial fresh passive network map snapshot.
    fn refresh_network_map(&self) {
        let seq = *self.redeemer.connectivity_changes().borrow();
        let local_fp = self.local_phone_fingerprint();
        let inputs = self.network_map_inputs();
        let live = self.redeemer.live_outgoing_connections();
        let (discovery, discovery_standing) = self.network_map_discovery();
        let remote_snapshot = self.remote_topology.snapshot();
        self.network_map.refresh_on_connectivity_change(
            &local_fp,
            seq,
            &inputs,
            &live,
            &discovery,
            discovery_standing,
            &remote_snapshot,
            |rep, dir, peer, cid| {
                self.remote_topology
                    .has_live_detail_ref(rep, dir, peer, cid)
            },
        );
    }

    /// Publishes a network map snapshot after a genuine `Redeemer`
    /// connectivity/transport observation update.
    fn refresh_network_map_on_connectivity_change(&self, seq: u64) {
        let local_fp = self.local_phone_fingerprint();
        let inputs = self.network_map_inputs();
        let live = self.redeemer.live_outgoing_connections();
        let (discovery, discovery_standing) = self.network_map_discovery();
        let remote_snapshot = self.remote_topology.snapshot();
        self.network_map.refresh_on_connectivity_change(
            &local_fp,
            seq,
            &inputs,
            &live,
            &discovery,
            discovery_standing,
            &remote_snapshot,
            |rep, dir, peer, cid| {
                self.remote_topology
                    .has_live_detail_ref(rep, dir, peer, cid)
            },
        );
    }

    /// Re-projects the network map while preserving current freshness (e.g.
    /// when pairings, discovery, explicit checks, remote topology, or listing
    /// state change without fresh post-wake transport evidence).
    fn refresh_network_map_preserving_freshness(&self) {
        let local_fp = self.local_phone_fingerprint();
        let inputs = self.network_map_inputs();
        let live = self.redeemer.live_outgoing_connections();
        let (discovery, discovery_standing) = self.network_map_discovery();
        let remote_snapshot = self.remote_topology.snapshot();
        self.network_map.refresh_preserving_freshness(
            &local_fp,
            &inputs,
            &live,
            &discovery,
            discovery_standing,
            &remote_snapshot,
            |rep, dir, peer, cid| {
                self.remote_topology
                    .has_live_detail_ref(rep, dir, peer, cid)
            },
        );
    }

    /// Updates Low Data Mode (`NWPath.isConstrained`) on the passive network
    /// map without invalidating current freshness.
    fn set_network_map_low_data_mode(&self, enabled: bool) {
        let local_fp = self.local_phone_fingerprint();
        let inputs = self.network_map_inputs();
        let live = self.redeemer.live_outgoing_connections();
        let (discovery, discovery_standing) = self.network_map_discovery();
        let remote_snapshot = self.remote_topology.snapshot();
        self.network_map.set_low_data_mode(
            enabled,
            &local_fp,
            &inputs,
            &live,
            &discovery,
            discovery_standing,
            &remote_snapshot,
            |rep, dir, peer, cid| {
                self.remote_topology
                    .has_live_detail_ref(rep, dir, peer, cid)
            },
        );
    }

    /// Marks local network map observations stale immediately on wake, route
    /// change, or genuine foreground return, withdrawing backup readiness,
    /// discovery matches, and measurements until genuine post-wake transport
    /// evidence arrives.
    fn mark_network_map_refreshing(&self) {
        let seq = *self.redeemer.connectivity_changes().borrow();
        let local_fp = self.local_phone_fingerprint();
        let inputs = self.network_map_inputs();
        let live = self.redeemer.live_outgoing_connections();
        let (discovery, discovery_standing) = self.network_map_discovery();
        let remote_snapshot = self.remote_topology.snapshot();
        self.network_map.mark_refreshing(
            &local_fp,
            seq,
            &inputs,
            &live,
            &discovery,
            discovery_standing,
            &remote_snapshot,
            |rep, dir, peer, cid| {
                self.remote_topology
                    .has_live_detail_ref(rep, dir, peer, cid)
            },
        );
    }

    /// Whether a login may be asked for at the Relay at `address`: one a
    /// Remote held offers, or the Invite last read.
    fn offers_relay(&self, address: &str) -> bool {
        let offered = |way: &shaman_protocol::Way| matches!(way, shaman_protocol::Way::Relay(relay) if relay == address);
        self.remotes
            .held()
            .iter()
            .any(|stored| stored.remote.ways.iter().any(offered))
            || self
                .invited_relays
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .iter()
                .any(|relay| relay == address)
    }

    /// Whether a window made now would have its Landing stand at `stored`, and
    /// every window that lives, each with whether its Landing stands there.
    fn windows_at(&self, stored: &shaman_pairing::StoredRemote) -> StoodThere {
        let fingerprint = &stored.remote.fingerprint;
        StoodThere {
            next: self.landings.begins_at(fingerprint),
            windows: self
                .windows
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .iter()
                .filter_map(Weak::upgrade)
                .map(|window| {
                    let there = window.landing.stands_at().as_ref() == Some(fingerprint);
                    (window, there)
                })
                .collect(),
        }
    }

    /// The Remote held, its Pairing made, whose key's fingerprint is
    /// `fingerprint`.
    fn held_remote(&self, fingerprint: &str) -> Option<shaman_pairing::StoredRemote> {
        self.remotes
            .held()
            .into_iter()
            .find(|stored| stored.remote.fingerprint == fingerprint)
    }

    /// Renames the Remote whose key's fingerprint is `remote` to `name`.
    async fn rename_remote(&self, remote: &str, name: &str) -> Result<(), ActError> {
        // One change to the Remotes at a time, a pairing's included.
        let _pairing = self.pairing.lock().await;
        let stored = self.held_remote(remote).ok_or_else(remotes::gone)?;
        shaman_pairing::validate_remote_name(name).map_err(|failure| ActError::Invalid {
            message: failure.message,
        })?;
        let was = stored.remote.name;
        if was == name {
            return Ok(());
        }
        if self
            .redeemer
            .records()
            .iter()
            .any(|other| other.remote.name == name)
        {
            return Err(ActError::Invalid {
                message: format!("This phone holds another server as {name}; choose another name"),
            });
        }
        self.redeemer
            .rename_remote(&was, name)
            .map_err(|failure| match failure.code {
                shaman_protocol::SessionErrorCode::RemoteNotFound => remotes::gone(),
                _ => ActError::Invalid {
                    message: failure.message,
                },
            })?;
        let (from, to) = (was.clone(), name.to_owned());
        // Renamed, it is renamed wherever it is shown, kept or not: a record
        // that could not be written now is written whole by the next change.
        let shown = self
            .change_record_shown(move |record| record.rename(&from, &to))
            .await;
        if let Err(error) = shown {
            tracing::warn!("a Remote was renamed but this phone's records were not kept: {error}");
        }
        // Held a moment, so what reads the Remote again under its new name
        // goes on over the connections it was read over, dialling nothing.
        let client = self.redeemer.client_of(name);
        let held_for = self.timings.check_deadline;
        tokio::spawn(async move {
            tokio::time::sleep(held_for).await;
            drop(client);
        });
        self.listing.follow(&self.remotes.held());
        self.remotes.renamed(&was, name);
        Ok(())
    }

    /// Removes the Remote whose key's fingerprint is `remote`, asking it to
    /// withdraw this phone's Peer first.
    async fn remove_remote(&self, remote: &str) -> Result<(), ActError> {
        let _pairing = self.pairing.lock().await;
        let stored = self.held_remote(remote).ok_or_else(remotes::gone)?;
        let stood_there = self.windows_at(&stored);
        let removal = self
            .redeemer
            .remove_remote(&stored.remote.name)
            .await
            .map_err(|failure| match failure.code {
                shaman_protocol::SessionErrorCode::RemoteNotFound => remotes::gone(),
                _ => ActError::failed(anyhow::anyhow!(failure.message)),
            })?;
        self.forgotten(
            &stored,
            remotes::Ending::Removed {
                acknowledged: removal.acknowledged,
            },
            stood_there,
        )
        .await;
        Ok(())
    }

    /// Forgets the Remote `name`, whose Pairing `generation` its Server
    /// ended by refusing this phone's key, where that Pairing still stands
    /// here.
    async fn pairing_ended(&self, name: &str, generation: u64) {
        let _pairing = self.pairing.lock().await;
        let Some(stored) = self
            .remotes
            .held()
            .into_iter()
            .find(|stored| stored.remote.name == name && stored.generation == generation)
        else {
            return;
        };
        let stood_there = self.windows_at(&stored);
        if let Err(failure) = self.redeemer.delete_remote(name) {
            tracing::warn!(
                "{name} ended its pairing and was not forgotten: {}",
                failure.message
            );
            return;
        }
        self.forgotten(&stored, remotes::Ending::EndedThere, stood_there)
            .await;
    }

    /// Forgets everything held of `stored`, whose record is gone, as its
    /// Pairing ended by `ending`: what was remembered for it, its drafts,
    /// its Sessions and its ways, moving each window's Landing that stood
    /// there, as `stood_there` says of each window, to the Remote last chosen
    /// that is still held, or to none, and saying so in that window alone.
    /// Where no window's stood there, why it ended is said once, where there
    /// is anything to say, by the oldest window that stands; and where no
    /// window lives, by the first to stand, as its Landing would have.
    async fn forgotten(
        &self,
        stored: &shaman_pairing::StoredRemote,
        ending: remotes::Ending,
        stood_there: StoodThere,
    ) {
        let name = stored.remote.name.clone();
        // A window holding a screen that steps back for it says so, and why,
        // in place of the rest.
        let stepping = stood_there
            .windows
            .iter()
            .map(|(window, _)| window.notices.steps_back_for(&stored.remote.fingerprint))
            .collect::<Vec<_>>();
        // No window lives to have stood there: it is kept, before anything is
        // awaited, so a window made meanwhile finds it, for the window whose
        // scene kept its Landing there to say, or else the first to stand.
        if stood_there.windows.is_empty() {
            self.ended_unclaimed
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(EndedUnclaimed {
                    fingerprint: stored.remote.fingerprint.clone(),
                    name: name.clone(),
                    ending,
                    next_stood_there: stood_there.next,
                    told: false,
                    said: None,
                });
        }
        // Moved before anything is awaited, so nothing begins where the phone
        // is no longer paired.
        self.landings.leave(&stored.remote.fingerprint);
        // Said of where each went as it went there, whatever is found there
        // meanwhile.
        let moved = stood_there
            .windows
            .iter()
            .filter(|(_, there)| *there)
            .map(|(window, _)| (window, Self::begins_in(window)))
            .collect::<Vec<_>>();
        let forgotten = name.clone();
        let landings = self.landings.clone();
        let shown = self
            .change_record_shown(move |record| {
                record.forget(&forgotten);
                record.landing = landings.remembered();
            })
            .await;
        if let Err(error) = shown {
            tracing::warn!("{name} was forgotten but this phone's records were not kept: {error}");
        }
        // Following the Remotes held drops its drafts, the Landing's among
        // them where it was written for it.
        self.listing.follow(&self.remotes.held());
        self.half_answers.forget_remote(&stored.remote.fingerprint);
        self.remotes.forget_ways(&name);
        self.remotes.refresh();
        let _ = self.lan_discovery.on_eligibility_changed();
        // A window whose Landing stood elsewhere is moved by nothing and says
        // nothing, and no window says a move that is not its own. Where no
        // window's stood there, what the phone is still to hear, that the
        // Remote removed it or may still list it, is said once, by one window.
        // Where no window lived, it was kept as it was forgotten, above.
        for ((window, _), _) in stood_there
            .windows
            .iter()
            .zip(&stepping)
            .filter(|((_, there), stepped)| **stepped && !*there)
        {
            window.notices.say(ending.stepped_back_words(&name));
        }
        if !moved.is_empty() {
            for (window, begins_in) in moved {
                if let Some(words) = ending.words(&name, begins_in.as_deref()) {
                    window.notices.say(words);
                }
            }
        } else if !stood_there.windows.is_empty()
            && !stepping.contains(&true)
            && let Some(words) = ending.words(&name, None)
        {
            self.listing.notices().say_unclaimed(words);
        }
    }

    /// Hears that `window`'s Landing was handed back where its scene kept it,
    /// at the Remote whose key's fingerprint is `remote`: where that Remote's
    /// Pairing ended as no window lived, the window says why, and where its
    /// Landing now stands, in place of what the first window to stand said.
    fn handed_back(&self, window: &window::Window, remote: &str) {
        let mut ended = self.ended_unclaimed();
        let Some(ended) = ended.iter_mut().find(|ended| ended.fingerprint == remote) else {
            return;
        };
        ended.told = true;
        if let Some((said, id)) = ended.said.take()
            && let Some(said) = said.upgrade()
        {
            said.notices.seen(id);
        }
        if let Some(words) = ended
            .ending
            .words(&ended.name, Self::begins_in(window).as_deref())
        {
            window.notices.say(words);
        }
    }

    /// Hears that `window` stands, as it follows its notices: the first to
    /// stand says why each Pairing that ended as no window lived ended, where
    /// no window handed back a Landing kept there has; with where its Landing
    /// stands only where that move was its own, as it was handed back nothing
    /// and would have begun there.
    fn stands(&self, window: &Arc<window::Window>) {
        let mut ended = self.ended_unclaimed();
        for ended in ended.iter_mut().filter(|ended| !ended.told) {
            ended.told = true;
            let begins_in = (!window.handed_back && ended.next_stood_there)
                .then(|| Self::begins_in(window))
                .flatten();
            if let Some(words) = ended.ending.words(&ended.name, begins_in.as_deref()) {
                ended.said = Some((Arc::downgrade(window), window.notices.say(words)));
            }
        }
    }

    /// Each Pairing that ended as no window lived, but those whose Remote is
    /// held again, paired since, which no window says.
    fn ended_unclaimed(&self) -> std::sync::MutexGuard<'_, Vec<EndedUnclaimed>> {
        let mut ended = self
            .ended_unclaimed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let held = self.remotes.held();
        ended.retain(|ended| {
            held.iter()
                .all(|stored| stored.remote.fingerprint != ended.fingerprint)
        });
        ended
    }

    /// Where a Session begun from `window`'s Landing now begins, in words,
    /// while the phone holds a Remote.
    fn begins_in(window: &window::Window) -> Option<String> {
        let origin = window.landing.origin();
        let begins_in = origin.borrow().begins_in()?.said.clone();
        Some(begins_in)
    }

    /// Whether `landing` may move to the Remote whose key's fingerprint is
    /// `remote`, as every Client judges it: refused where the phone holds it
    /// no more, or, asked again there and then, where one side is still too
    /// old for the other; and false where its answer is no longer wanted.
    async fn may_begin_on(
        &self,
        landing: &landing::WindowLanding,
        remote: &str,
    ) -> Result<bool, ActError> {
        let stored = self.held_remote(remote).ok_or_else(remotes::gone)?;
        match choose_to_begin_on(&stored.remote.name, self.listing.status(remote)) {
            RemoteChosen::Begin => Ok(true),
            // Its words are a computer's; that it is held no more is all a
            // phone has to say, as it forgets it by itself.
            RemoteChosen::Refused(_) => Err(remotes::gone()),
            RemoteChosen::AskAgain => {
                let asking = landing.ask(remote);
                let answer = self
                    .listing
                    .ask_again(remote, self.timings.check_deadline)
                    .await;
                if !landing.asked(asking) || self.held_remote(remote).is_none() {
                    return Ok(false);
                }
                answer.map(|()| true)
            }
        }
    }

    /// Keeps in the phone's file what it remembers of the Landing now. What
    /// was chosen stands whether or not it could be kept.
    async fn remember_landings(&self) {
        let landings = self.landings.clone();
        let kept = self
            .change_record_shown(move |record| record.landing = landings.remembered())
            .await;
        if let Err(error) = kept {
            tracing::warn!("where the landing was stood was not kept: {error}");
        }
    }

    /// The Landing of `window`, where it stands now.
    fn landing(&self, window: &window::Window) -> Landing {
        let standing = self.landings.standing(&window.landing);
        let known = standing
            .as_ref()
            .map_or_else(beginning::Known::default, |stands| {
                self.listing
                    .landing(&stands.remote, stands.workspace.as_ref())
            });
        let recents = standing
            .as_ref()
            .and_then(|stands| self.agents.borrow().get(&stands.remote).cloned())
            .unwrap_or_default();
        let query = window.model_query.borrow().clone();
        let chosen = window.landing.agent().borrow().clone();
        beginning::landing(
            standing.as_ref(),
            self.listing.remotes_offered(
                standing.as_ref().map(|stands| stands.fingerprint.as_str()),
                window.landing.asking().as_deref(),
            ),
            &known,
            window.landing_note.borrow().clone(),
            models::Choosing {
                chosen: chosen.as_ref(),
                recents: &recents,
                query: &query,
            },
        )
    }

    /// Why nothing can be begun from `window`'s Landing with the Agent chosen
    /// yet, where it is not known whether its Remote offers it.
    fn waits(&self, window: &window::Window) -> Option<LandingWaits> {
        let remote = self.landings.standing(&window.landing)?.remote;
        let known = self.listing.landing(&remote, None);
        beginning::waits(window.landing.agent().borrow().as_ref(), &known)
    }

    /// What `window`'s model selector chooses among, where its Landing
    /// stands one: the Remote it stands at, what that Remote offers, what is
    /// chosen, and the combinations kept for it.
    fn choosing(&self, window: &window::Window) -> Option<window::ModelsChosenAmong> {
        let remote = self.landings.standing(&window.landing)?.remote;
        let offer = self.listing.landing(&remote, None).offer?;
        let chosen = window.landing.agent().borrow().clone();
        Some(window::ModelsChosenAmong {
            chosen,
            recents: self
                .agents
                .borrow()
                .get(&remote)
                .cloned()
                .unwrap_or_default(),
            offer,
            remote,
        })
    }

    /// Changes the thin Client's own file by `change`, keeping it before
    /// "This device" is told: where it cannot be kept, nothing changes.
    async fn change_record(
        &self,
        change: impl FnOnce(&mut DeviceRecord) + Send + 'static,
    ) -> Result<(), ActError> {
        self.changing_record(change, false).await
    }

    /// Changes the thin Client's own file by `change`, telling "This device"
    /// whether or not it could be kept, as what the change records has been
    /// done already: where it could not, it is held, and
    /// kept by the next change, which writes the file whole.
    async fn change_record_shown(
        &self,
        change: impl FnOnce(&mut DeviceRecord) + Send + 'static,
    ) -> Result<(), ActError> {
        self.changing_record(change, true).await
    }

    async fn changing_record(
        &self,
        change: impl FnOnce(&mut DeviceRecord) + Send + 'static,
        shown_unkept: bool,
    ) -> Result<(), ActError> {
        let mut held = self.record.lock().await;
        let mut changed = held.clone();
        change(&mut changed);
        let written = changed.clone();
        let records = self.records.clone();
        let kept = tokio::task::spawn_blocking(move || records.write(&written))
            .await
            .map_err(|error| ActError::failed(anyhow::Error::from(error)))
            .and_then(|kept| kept.map_err(ActError::failed));
        if kept.is_ok() || shown_unkept {
            self.device.send_replace(ThisDevice::of(
                &changed,
                self.records.directory(),
                self.redeemer.protocol(),
            ));
            self.agents.send_if_modified(|agents| {
                let moved = *agents != changed.agents;
                if moved {
                    changed.agents.clone_into(agents);
                }
                moved
            });
            *held = changed;
        }
        kept
    }
}

/// A Pairing that ended while no window lived: the Remote, by its key's
/// fingerprint and its name, how it ended, and whether the next window's
/// Landing would have stood there; whether a window has said it, and the
/// window and notice the first to stand said it in, until a window whose scene
/// kept its Landing there says it in its place.
struct EndedUnclaimed {
    fingerprint: String,
    name: String,
    ending: remotes::Ending,
    next_stood_there: bool,
    told: bool,
    said: Option<(Weak<window::Window>, u64)>,
}

/// Where the Landings stood as a Pairing ended: whether the next window's
/// would have, and each window's that lives.
struct StoodThere {
    next: bool,
    windows: Vec<(Arc<window::Window>, bool)>,
}

/// Hears what "This device" shows, at once and on every change.
#[uniffi::export(with_foreign)]
pub trait DeviceListener: Send + Sync {
    fn changed(&self, device: ThisDevice);
}

/// Hears what the Servers section of the sheet shows, at once and on every
/// change.
#[uniffi::export(with_foreign)]
pub trait ServersListener: Send + Sync {
    fn changed(&self, servers: Servers);
}

/// Hears what the listing shows, at once and on every change.
#[uniffi::export(with_foreign)]
pub trait ListingListener: Send + Sync {
    fn changed(&self, listing: Listing);
}

/// Hears where a window's Landing stands, at once and on every change.
#[uniffi::export(with_foreign)]
pub trait LandingOriginListener: Send + Sync {
    fn changed(&self, origin: LandingOrigin);
}

/// Hears what the Landing shows, at once and on every change.
#[uniffi::export(with_foreign)]
pub trait LandingListener: Send + Sync {
    fn changed(&self, landing: Landing);
}

/// Hears what the Workspace Picker shows, at once and on every change.
#[uniffi::export(with_foreign)]
pub trait WorkspacesListener: Send + Sync {
    fn changed(&self, picker: WorkspacePicker);
}

/// Hears a composer's draft, at once and each time the core changes it on its
/// own.
#[uniffi::export(with_foreign)]
pub trait DraftListener: Send + Sync {
    fn changed(&self, draft: Draft);
}

/// Hears how a login at a Relay stands, at once and on every change.
#[uniffi::export(with_foreign)]
pub trait DeviceLoginListener: Send + Sync {
    fn changed(&self, login: DeviceLogin);
}

/// Hears what the core says of its own accord, at once and on every change.
#[uniffi::export(with_foreign)]
pub trait NoticeListener: Send + Sync {
    fn changed(&self, notice: Option<Notice>);
}

/// Hears whether any act is under way, at once and each time that changes.
#[uniffi::export(with_foreign)]
pub trait ActsListener: Send + Sync {
    fn changed(&self, under_way: bool);
}

/// What keeps a listener hearing; cancelled, or dropped, it hears no more.
#[derive(uniffi::Object)]
pub struct Subscription {
    task: Mutex<Option<JoinHandle<()>>>,
    on_cancel: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Subscription {
    fn of(task: JoinHandle<()>) -> Arc<Self> {
        Arc::new(Self {
            task: Mutex::new(Some(task)),
            on_cancel: Mutex::new(None),
        })
    }

    fn set_on_cancel(&self, callback: Box<dyn FnOnce() + Send>) {
        *self
            .on_cancel
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(callback);
    }
}

#[uniffi::export]
impl Subscription {
    pub fn cancel(&self) {
        if let Some(task) = self
            .task
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            task.abort();
        }
        if let Some(cb) = self
            .on_cancel
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            cb();
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Why the core could not be opened, in words for whoever opened it.
#[derive(Debug, PartialEq, Eq, uniffi::Error)]
pub enum OpenError {
    /// The records could not be read or kept, or the core could not start.
    Failed { message: String },
    /// The key the app handed in cannot prove this phone: it is of another
    /// kind, or it would not sign. Nothing was discarded; starting again
    /// under a new key is the user's to choose.
    KeyRefused { message: String },
}

impl From<anyhow::Error> for OpenError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed {
            message: format!("This phone's records could not be read: {error:#}"),
        }
    }
}

impl fmt::Display for OpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Failed { message } | Self::KeyRefused { message }) = self;
        formatter.write_str(message)
    }
}

impl std::error::Error for OpenError {}

/// Why an act failed, each case with words the core wrote. Whatever a screen
/// has a place for is a state of its model instead, and never one of these.
#[derive(Debug, PartialEq, Eq, uniffi::Error)]
pub enum ActError {
    /// No way to the Remote answered.
    Unreachable { message: String },
    /// The Server said no, in its own words.
    Refused { message: String },
    /// The Server does not let this phone do that. The Pairing stands, and
    /// asking again is refused again until its owner allows it there.
    Forbidden { message: String },
    /// The Session or Remote no longer exists.
    Gone { message: String },
    /// The core refused the input, shown beside it.
    Invalid { message: String },
}

impl ActError {
    /// A failure of the phone's own, which no Server said and no input
    /// caused.
    fn failed(error: anyhow::Error) -> Self {
        Self::Refused {
            message: format!("This phone could not do that: {error:#}"),
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::Unreachable { message }
            | Self::Refused { message }
            | Self::Forbidden { message }
            | Self::Gone { message }
            | Self::Invalid { message } => message,
        }
    }
}

impl fmt::Display for ActError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ActError {}

#[cfg(test)]
mod tests {
    use std::{
        sync::{atomic::Ordering, mpsc},
        time::Duration,
    };

    use base64::Engine as _;
    use shaman_client_model::identity_copy::NO_IDENTITY_CREATED_YET;
    use shaman_identity::Fingerprint;

    use super::*;
    use crate::pq_identity::test_enclave::{MemoryPhoneBlobStore, SoftwarePhoneEnclave};

    /// Every line of the core's source whose literal runs spaces together
    /// within its words, between the line's first and last quote: where a
    /// lost line continuation joins a long literal's lines.
    fn literal_runs_of_spaces() -> Vec<String> {
        fn visit(directory: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(directory).expect("read the core's source") {
                let path = entry.expect("read the core's source").path();
                if path.is_dir() {
                    visit(&path, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let source = std::fs::read_to_string(&path).expect("read a source file");
                    for (number, line) in source.lines().enumerate() {
                        let (Some(first), Some(last)) = (line.find('"'), line.rfind('"')) else {
                            continue;
                        };
                        if first < last && joins_words(&line[first + 1..last]) {
                            found.push(format!("{}:{}: {line}", path.display(), number + 1));
                        }
                    }
                }
            }
        }
        let mut found = Vec::new();
        visit(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut found,
        );
        found
    }

    /// Whether `quoted` runs spaces together between two words, as a lost
    /// line continuation does: not at its edges, nor beside an escape such
    /// as `\n`, where a test pads its input on purpose.
    fn joins_words(quoted: &str) -> bool {
        let characters = quoted.chars().collect::<Vec<_>>();
        let mut at = 0;
        while at < characters.len() {
            if characters[at] != ' ' {
                at += 1;
                continue;
            }
            let start = at;
            while at < characters.len() && characters[at] == ' ' {
                at += 1;
            }
            let escaped_before = start >= 2 && characters[start - 2] == '\\';
            let worded = start > 0 && at < characters.len() && characters[at] != '\\';
            if at - start >= 2 && worded && !escaped_before {
                return true;
            }
        }
        false
    }

    /// No word the core writes runs spaces together, as one does where a
    /// long literal's line continuation was lost.
    #[test]
    fn no_literal_of_the_core_runs_spaces_together() {
        let found = literal_runs_of_spaces();
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// How long a test waits for the listener to hear something it must.
    const HEARD_WITHIN: Duration = Duration::from_secs(5);

    /// A phone Secure Enclave + Keychain test double pair.
    struct TestPhoneHardware {
        enclave: Arc<SoftwarePhoneEnclave>,
        store: Arc<MemoryPhoneBlobStore>,
    }

    impl TestPhoneHardware {
        fn new() -> Self {
            Self {
                enclave: Arc::new(SoftwarePhoneEnclave::default()),
                store: Arc::new(MemoryPhoneBlobStore::default()),
            }
        }
    }

    fn open(
        directory: &std::path::Path,
        hw: &TestPhoneHardware,
    ) -> Result<Arc<ThinClient>, OpenError> {
        ThinClient::open(
            directory.to_string_lossy().into_owned(),
            hw.enclave.clone(),
            hw.store.clone(),
            None,
        )
    }

    fn opened(directory: &std::path::Path, hw: &TestPhoneHardware) -> Arc<ThinClient> {
        open(directory, hw).expect("open the core")
    }

    /// Runs an act to its end from outside the core's runtime, as Swift does.
    fn act<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime to wait on")
            .block_on(future)
    }

    struct Heard(Mutex<mpsc::Sender<ThisDevice>>);

    impl DeviceListener for Heard {
        fn changed(&self, device: ThisDevice) {
            let _ = self.0.lock().unwrap().send(device);
        }
    }

    fn listening(core: &ThinClient) -> (Arc<Subscription>, mpsc::Receiver<ThisDevice>) {
        let (sender, heard) = mpsc::channel();
        let subscription = core.watch_device(Arc::new(Heard(Mutex::new(sender))));
        (subscription, heard)
    }

    /// What "This device" shows at once over the core kept in `directory`.
    fn shown(directory: &std::path::Path, hw: &TestPhoneHardware) -> ThisDevice {
        let core = opened(directory, hw);
        let (_subscription, heard) = listening(&core);
        heard.recv_timeout(HEARD_WITHIN).expect("heard at once")
    }

    /// What the directory holds, by name.
    fn held(directory: &std::path::Path) -> Vec<String> {
        let mut names = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    /// Records of a paired phone: a Remote, a Relay entry and drafts.
    fn keep_records(directory: &std::path::Path) {
        std::fs::write(
            directory.join(shaman_pairing::REMOTES_FILE),
            br#"[{"name":"laptop"}]"#,
        )
        .unwrap();
        std::fs::write(
            directory.join(shaman_pairing::relay::RELAYS_FILE),
            br#"[{"url":"https://relay.example.com"}]"#,
        )
        .unwrap();
        std::fs::write(
            directory.join("drafts.json"),
            br#"{"session":"half a thought"}"#,
        )
        .unwrap();
        std::fs::create_dir(directory.join("kept")).unwrap();
        std::fs::write(directory.join("kept").join("more.json"), b"{}").unwrap();
    }

    #[test]
    fn a_new_phone_defers_identity_creation_until_first_use() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core_dir = directory.path().join("core");
        let core = opened(&core_dir, &hw);
        let (_subscription, heard) = listening(&core);
        let initial = heard.recv_timeout(HEARD_WITHIN).expect("heard at once");
        assert_eq!(initial.name, "iPhone");
        assert_eq!(initial.identity_state, LocalPhoneIdentityState::Absent);
        assert_eq!(initial.identity_status, NO_IDENTITY_CREATED_YET);
        assert_eq!(initial.fingerprint, "");
        assert_eq!(initial.pair_again, None);
        assert_eq!(initial.protocol_version, shaman_protocol::PROTOCOL_VERSION);
        assert_eq!(hw.enclave.create_calls.load(Ordering::SeqCst), 0);
        assert!(
            initial.name_note.contains("paired from now on"),
            "{}",
            initial.name_note
        );

        // First use creates the Secure Enclave ML-DSA-87 identity and updates ThisDevice.
        let identity = core.identity().expect("create on first use");
        let after = heard
            .recv_timeout(HEARD_WITHIN)
            .expect("ThisDevice updates on first use");
        assert_eq!(after.identity_state, LocalPhoneIdentityState::Present);
        assert_eq!(after.identity_status, "In the Secure Enclave (ML-DSA-87)");
        assert_eq!(after.fingerprint, identity.fingerprint().to_hex());
        assert_eq!(after.fingerprint.len(), 64);
        assert_eq!(hw.enclave.create_calls.load(Ordering::SeqCst), 1);

        // Reopening reuses the saved identity without creating a new key.
        drop(core);
        let reopened = shown(&core_dir, &hw);
        assert_eq!(reopened.fingerprint, after.fingerprint);
        assert_eq!(reopened.identity_state, LocalPhoneIdentityState::Present);
        assert_eq!(hw.enclave.create_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn legacy_p256_phone_state_migrates_automatically_keeping_name_and_deferring_creation() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        hw.store
            .insert_raw("legacy-p256-account", b"legacy-p256-blob".to_vec());
        let legacy_device = serde_json::json!({
            "name": "Pocket",
            "key": {
                "fingerprint": Fingerprint::from_bytes([0x42; 32]).to_hex(),
                "certificate": base64::engine::general_purpose::STANDARD.encode(b"fake-legacy-cert")
            },
            "pair_again": false,
            "turned": ["desk"],
            "workspaces": {},
            "agents": {}
        });
        std::fs::write(
            directory.path().join(device::RECORD_FILE),
            serde_json::to_vec(&legacy_device).unwrap(),
        )
        .unwrap();
        keep_records(directory.path());

        let core = ThinClient::open(
            directory.path().to_string_lossy().into_owned(),
            hw.enclave.clone(),
            hw.store.clone(),
            Some("legacy-p256-account".to_owned()),
        )
        .expect("open migrates legacy state");
        let (_subscription, heard) = listening(&core);
        let device = heard.recv_timeout(HEARD_WITHIN).unwrap();
        assert_eq!(device.name, "Pocket", "device name preserved");
        assert_eq!(device.pair_again, None, "no migration notice on cutover");
        assert_eq!(device.identity_state, LocalPhoneIdentityState::Absent);
        assert_eq!(device.identity_status, NO_IDENTITY_CREATED_YET);
        assert_eq!(hw.enclave.create_calls.load(Ordering::SeqCst), 0);
        assert!(!hw.store.contains("legacy-p256-account"));
        assert_eq!(held(directory.path()), [device::RECORD_FILE]);
    }

    #[test]
    fn missing_or_refused_key_preserves_records_and_guarded_recovery_replaces_it() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        let old_fp = core.identity().unwrap().fingerprint().to_hex();
        act(core.rename_device("Pocket".to_owned())).expect("renamed");
        drop(core);
        keep_records(directory.path());

        // Simulate permanent key loss (missing from Keychain).
        let fresh_hw = TestPhoneHardware::new();
        let Err(OpenError::KeyRefused { message }) = open(directory.path(), &fresh_hw) else {
            panic!("missing Keychain blob beside phone-identity.json must fail as KeyRefused");
        };
        assert!(message.contains("missing from the Keychain"), "{message}");
        // Existing remotes and drafts are preserved untouched until explicit recovery!
        assert!(directory.path().join(shaman_pairing::REMOTES_FILE).exists());
        assert!(directory.path().join("drafts.json").exists());

        // Guarded recovery prepares, verifies, clears remote state keeping name, and commits.
        let custody = PhoneIdentityCustody::new(
            directory.path().to_string_lossy().into_owned(),
            fresh_hw.enclave.clone(),
            fresh_hw.store.clone(),
        );
        let prepared = custody.prepare_replacement().expect("prepare replacement");
        let summary = custody
            .commit_replacement_with_summary(prepared)
            .expect("commit replacement");
        assert_eq!(summary.preserved_device_name, "Pocket");
        assert!(summary.had_relationships);
        assert_ne!(summary.loaded.fingerprint(), old_fp);

        // Reopening shows preserved name, new fingerprint, pair_again notice, and no old files.
        let core = opened(directory.path(), &fresh_hw);
        let (_subscription, heard) = listening(&core);
        let device = heard.recv_timeout(HEARD_WITHIN).unwrap();
        assert_eq!(device.name, "Pocket");
        assert_eq!(device.fingerprint, summary.loaded.fingerprint());
        let said = device.pair_again.expect("says this phone must pair again");
        assert!(said.contains("Pair with each of them again"), "{said}");
        assert!(device.lingering_authority_warning.is_some());
        assert_eq!(
            held(directory.path()),
            [PHONE_IDENTITY_FILE, device::RECORD_FILE]
        );

        // Dismissing pair_again persists across restarts.
        act(core.dismiss_pair_again()).expect("dismissed");
        assert_eq!(heard.recv_timeout(HEARD_WITHIN).unwrap().pair_again, None);
        drop(core);
        assert_eq!(shown(directory.path(), &fresh_hw).pair_again, None);
    }

    #[test]
    fn guarded_recovery_without_prior_remotes_sets_no_pair_again_notice() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        let _ = core.identity().unwrap();
        drop(core);
        std::fs::write(directory.path().join(shaman_pairing::REMOTES_FILE), b"[]").unwrap();
        std::fs::write(directory.path().join("drafts.json"), b"{}").unwrap();

        let fresh_hw = TestPhoneHardware::new();
        let custody = PhoneIdentityCustody::new(
            directory.path().to_string_lossy().into_owned(),
            fresh_hw.enclave.clone(),
            fresh_hw.store.clone(),
        );
        let prepared = custody.prepare_replacement().unwrap();
        let summary = custody.commit_replacement_with_summary(prepared).unwrap();
        assert!(!summary.had_relationships);

        let device = shown(directory.path(), &fresh_hw);
        assert_eq!(device.pair_again, None);
        assert_eq!(
            held(directory.path()),
            [PHONE_IDENTITY_FILE, device::RECORD_FILE]
        );
    }

    #[test]
    fn a_rename_is_heard_and_kept_from_one_run_to_the_next() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        let (_subscription, heard) = listening(&core);
        assert_eq!(heard.recv_timeout(HEARD_WITHIN).unwrap().name, "iPhone");

        act(core.rename_device("  Pocket phone ".to_owned())).expect("renamed");
        assert_eq!(
            heard.recv_timeout(HEARD_WITHIN).unwrap().name,
            "Pocket phone",
            "kept as the Serving side would keep it"
        );
        drop(core);

        assert_eq!(shown(directory.path(), &hw).name, "Pocket phone");
    }

    #[test]
    fn a_name_the_serving_side_would_not_keep_is_refused_in_its_words_and_changes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        let (_subscription, heard) = listening(&core);
        heard.recv_timeout(HEARD_WITHIN).unwrap();

        let refused = act(core.rename_device("everywhere".to_owned())).expect_err("refused");
        assert_eq!(
            refused,
            ActError::Invalid {
                message: shaman_pairing::PeerNameRefusal::Everywhere.to_string()
            }
        );
        let refused = act(core.rename_device("n".repeat(65))).expect_err("refused");
        assert!(matches!(refused, ActError::Invalid { .. }), "{refused:?}");

        assert!(
            heard.recv_timeout(Duration::from_millis(50)).is_err(),
            "nothing changed to be heard"
        );
        drop(core);
        assert_eq!(shown(directory.path(), &hw).name, "iPhone");
    }

    #[test]
    fn a_cancelled_listener_hears_no_more() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        let (subscription, heard) = listening(&core);
        heard.recv_timeout(HEARD_WITHIN).unwrap();
        subscription.cancel();

        act(core.rename_device("phone".to_owned())).expect("renamed");
        assert!(heard.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn an_act_its_server_does_not_answer_fails_as_unreachable_within_its_bound() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = ThinClient::open_with(
            directory.path().to_string_lossy().into_owned(),
            hw.enclave,
            hw.store,
            None,
            CoreTimings {
                act_bound: Duration::from_millis(20),
                ..CoreTimings::default()
            },
        )
        .expect("open the core");

        let unanswered = act(core.act(std::future::pending())).expect_err("bounded");
        assert_eq!(
            unanswered,
            ActError::Unreachable {
                message: "The server did not answer in time".to_owned()
            }
        );
        assert_eq!(act(core.act(async { Ok(()) })), Ok(()));
    }

    /// The core kept in `directory`, writing a draft `after` its last
    /// change.
    fn writing_drafts_after(
        directory: &std::path::Path,
        hw: &TestPhoneHardware,
        after: Duration,
    ) -> Arc<ThinClient> {
        ThinClient::open_with(
            directory.to_string_lossy().into_owned(),
            hw.enclave.clone(),
            hw.store.clone(),
            None,
            CoreTimings {
                draft_written_after: after,
                ..CoreTimings::default()
            },
        )
        .expect("open the core")
    }

    /// Ends the core as iOS ends the app, with nothing more done.
    fn ended(core: Arc<ThinClient>) {
        drop(core);
    }

    /// The Landing's key, which a draft is kept under whatever Remotes the
    /// phone holds.
    fn landing() -> String {
        beginning::LANDING_DRAFT.to_owned()
    }

    #[test]
    fn a_draft_is_there_after_the_app_is_ended_a_moment_after_typing_stops() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = writing_drafts_after(directory.path(), &hw, Duration::from_millis(20));
        core.clone()
            .window(None)
            .set_draft(landing(), "Tidy".to_owned(), 0);
        core.clone()
            .window(None)
            .set_draft(landing(), "Tidy the build".to_owned(), 0);
        let drafts = directory.path().join(drafts::DRAFTS_FILE);
        let deadline = std::time::Instant::now() + HEARD_WITHIN;
        while !drafts.exists() {
            assert!(std::time::Instant::now() < deadline, "never written");
            std::thread::sleep(Duration::from_millis(2));
        }
        ended(core);

        let core = opened(directory.path(), &hw);
        assert_eq!(
            core.clone().window(None).draft(landing()),
            Draft {
                text: "Tidy the build".to_owned(),
                version: 0,
                given: Vec::new(),
                written_here: true,
            }
        );
    }

    #[test]
    fn a_draft_is_written_as_the_app_leaves_the_front_and_not_before_typing_stops() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = writing_drafts_after(directory.path(), &hw, Duration::from_secs(3_600));
        core.clone()
            .window(None)
            .set_draft(landing(), "still typing".to_owned(), 0);
        ended(core);
        let core = writing_drafts_after(directory.path(), &hw, Duration::from_secs(3_600));
        assert_eq!(
            core.clone().window(None).draft(landing()).text,
            "",
            "ended before a moment passed"
        );

        core.clone()
            .window(None)
            .set_draft(landing(), "Tidy the build".to_owned(), 0);
        core.left_front();
        ended(core);
        assert_eq!(
            opened(directory.path(), &hw)
                .window(None)
                .draft(landing())
                .text,
            "Tidy the build"
        );
    }

    /// Has the core hold a Remote reached by no way under each of `names`.
    fn hold(core: &ThinClient, names: &[&str]) {
        let held = names
            .iter()
            .enumerate()
            .map(|(idx, name)| shaman_pairing::StoredRemote {
                remote: shaman_protocol::Remote {
                    edit_revision: Default::default(),
                    name: (*name).to_owned(),
                    fingerprint: format!("{name}-key"),
                    ways: Vec::new(),
                    status: shaman_protocol::RemoteStatus::Available,
                    icon: None,
                    capabilities: None,
                    posture_ceiling: None,
                    identity: None,
                    network_sharing: Default::default(),
                },
                server_pin: Fingerprint::from_bytes([(idx as u8).wrapping_add(1); 32]),
                answered: Vec::new(),
                generation: 1,
                offer: None,
                uncommitted: false,
                direct_ways: Default::default(),
            })
            .collect::<Vec<_>>();
        let kept = core.inner.redeemer.change_remotes(|remotes| {
            *remotes = held;
            Ok(())
        });
        assert!(kept.is_ok(), "hold the Remotes");
        core.inner.remotes.refresh();
    }

    /// Where a Landing stands, as its Remote and Workspace are named.
    fn stands(core: &ThinClient, landing: &landing::WindowLanding) -> Option<String> {
        let stands = core.inner.landings.standing(landing)?;
        Some(match stands.workspace {
            Some(workspace) => format!("{} · {}", stands.remote, workspace.name),
            None => stands.remote,
        })
    }

    fn workspace(name: &str) -> landing::LandingPlace {
        landing::LandingPlace {
            id: shaman_protocol::WorkspaceId(name.to_owned()),
            path: name.into(),
            name: name.to_owned(),
            cloned_from: None,
        }
    }

    #[test]
    fn a_landing_begins_where_one_was_last_chosen_and_is_moved_by_no_other_windows_choice() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        let landings = &core.inner.landings;
        let first = landings.window();
        assert_eq!(*first.origin().borrow(), LandingOrigin::Nowhere);

        // The only Remote there is, and then no other for being paired.
        hold(&core, &["desk"]);
        landings.stand_at_the_only_remote();
        assert_eq!(stands(&core, &first).as_deref(), Some("desk"));
        hold(&core, &["desk", "lab"]);
        landings.stand_at_the_only_remote();
        assert_eq!(stands(&core, &first).as_deref(), Some("desk"));

        assert!(landings.choose_workspace(&first, "lab-key", workspace("notes")));
        assert!(landings.choose_workspace(&first, "desk-key", workspace("shaman")));
        assert!(landings.choose_remote(&first, "lab-key", None));
        assert_eq!(
            stands(&core, &first).as_deref(),
            Some("lab"),
            "finding a workspace there"
        );
        let second = landings.window();
        assert_eq!(
            stands(&core, &second).as_deref(),
            Some("lab"),
            "to look first in the Workspace last chosen there, which may be gone"
        );
        assert!(landings.choose_workspace(&second, "desk-key", workspace("dotfiles")));
        assert_eq!(stands(&core, &first).as_deref(), Some("lab"));
        assert_eq!(
            landings
                .window()
                .origin()
                .borrow()
                .begins_in()
                .unwrap()
                .said,
            "New sessions begin in desk"
        );
    }

    #[test]
    fn with_several_remotes_and_none_chosen_a_landing_stands_at_none() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        hold(&core, &["desk", "lab"]);
        let landings = &core.inner.landings;
        let window = landings.window();
        assert_eq!(stands(&core, &window), None);
        assert_eq!(
            window.origin().borrow().begins_in().unwrap().said,
            "New sessions begin where you choose"
        );
        assert!(landings.choose_remote(&landings.window(), "lab-key", None));
        assert_eq!(stands(&core, &window), None, "another window's choice");
    }

    #[test]
    fn a_remote_left_sends_the_landings_there_to_the_one_chosen_before_it_or_to_none() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        hold(&core, &["desk", "lab", "attic", "shed"]);
        let landings = &core.inner.landings;
        let [there, elsewhere] = [landings.window(), landings.window()];
        assert!(landings.choose_workspace(&elsewhere, "lab-key", workspace("notes")));
        assert!(landings.choose_workspace(&there, "desk-key", workspace("shaman")));
        assert_eq!(
            stands(&core, &elsewhere).as_deref(),
            Some("lab · notes"),
            "its own"
        );

        hold(&core, &["lab", "attic", "shed"]);
        landings.leave("desk-key");
        assert_eq!(stands(&core, &there).as_deref(), Some("lab"));
        hold(&core, &["attic", "shed"]);
        landings.leave("lab-key");
        assert_eq!(stands(&core, &there), None, "none was chosen before it");
        hold(&core, &["shed"]);
        landings.leave("attic-key");
        assert_eq!(
            stands(&core, &there).as_deref(),
            Some("shed"),
            "the only one left"
        );
    }

    #[test]
    fn a_remote_whose_pairing_ended_as_it_was_chosen_is_neither_stood_on_nor_remembered() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        hold(&core, &["desk", "lab", "attic"]);
        let landings = &core.inner.landings;
        let window = landings.window();
        assert!(landings.choose_workspace(&window, "desk-key", workspace("shaman")));
        let kept = landings.kept(&window);

        // It ended since it was seen that a Session may begin there, its
        // Landings moved before this one came to it.
        hold(&core, &["desk", "attic"]);
        landings.leave("lab-key");
        let remembered = landings.remembered();
        assert!(!landings.choose_remote(&window, "lab-key", None));
        assert!(!landings.choose_workspace(&window, "lab-key", workspace("notes")));
        assert_eq!(landings.kept(&window), kept, "it stays where it was");
        assert_eq!(landings.remembered(), remembered);
    }

    #[test]
    fn what_was_found_for_one_stand_of_a_landing_is_no_part_of_the_next() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        hold(&core, &["desk", "lab"]);
        let landings = &core.inner.landings;
        let window = landings.window();
        let stood = |remote| {
            assert!(landings.choose_remote(&window, remote, None));
            window.stand()
        };
        let at_the_lab = stood("lab-key");
        let at_the_desk = stood("desk-key");

        assert!(!window.found(at_the_lab, Some(workspace("notes"))));
        assert!(!window.found(at_the_lab, None));
        assert_eq!(stands(&core, &window).as_deref(), Some("desk"));
        assert!(
            landings.standing(&window).unwrap().finding,
            "it still looks for one of the desk's"
        );

        assert!(window.found(at_the_desk, Some(workspace("shaman"))));
        assert!(!window.found(at_the_desk, Some(workspace("dotfiles"))));
        landings.show();
        assert_eq!(stands(&core, &window).as_deref(), Some("desk · shaman"));
    }

    #[test]
    fn a_landing_moved_between_two_workspaces_of_one_name_is_told_of() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        hold(&core, &["desk"]);
        let landings = &core.inner.landings;
        let window = landings.window();
        let work = workspace("shaman");
        let play = landing::LandingPlace {
            id: shaman_protocol::WorkspaceId("elsewhere".to_owned()),
            ..work.clone()
        };
        assert!(landings.choose_workspace(&window, "desk-key", work));
        let mut origin = window.origin();
        let kept = landings.kept(&window);
        origin.mark_unchanged();
        landings.show();
        assert!(!origin.has_changed().unwrap(), "it stands where it did");

        assert!(landings.choose_workspace(&window, "desk-key", play));
        assert!(
            origin.has_changed().unwrap(),
            "the scene keeps where it stands as it is told"
        );
        assert_ne!(landings.kept(&window), kept);
    }

    #[test]
    fn an_answer_asked_for_moves_nothing_once_another_is_or_the_reader_left() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        hold(&core, &["desk", "lab"]);
        let landings = &core.inner.landings;
        let window = landings.window();

        let asked = window.ask("lab-key");
        assert_eq!(window.asking().as_deref(), Some("lab-key"));
        assert!(window.asked(asked), "still wanted");
        assert_eq!(window.asking(), None);

        let asked = window.ask("lab-key");
        window.ask("desk-key");
        assert!(!window.asked(asked), "another was asked since");
        let asked = window.ask("lab-key");
        assert!(landings.choose_workspace(&window, "desk-key", workspace("shaman")));
        assert!(!window.asked(asked), "another was chosen since");
        let asked = window.ask("lab-key");
        window.stop_asking();
        assert!(!window.asked(asked), "the reader left");
    }

    #[test]
    fn nothing_begins_with_another_agent_while_the_one_chosen_is_not_known_to_be_offered() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        hold(&core, &["desk"]);
        let landings = &core.inner.landings;
        let first = core.clone().window(None);
        assert!(landings.choose_workspace(first.landing(), "desk-key", workspace("shaman")));
        landings.choose_agent(
            first.landing(),
            serde_json::from_value(serde_json::json!({
                "provider": "claude", "model": "fable", "options": []
            }))
            .unwrap(),
        );

        let begun = first.begin_session("Tidy up".to_owned(), false);
        let Err(ActError::Invalid { message }) = begun else {
            panic!("begun with another");
        };
        assert_eq!(
            message,
            "The models are still loading. A session can begin once they have."
        );
        // The server's own taken, it is waited on for nothing, and another
        // window still begins with what the phone remembers.
        first.leave_model_to_server();
        assert_eq!(core.inner.waits(first.window()), None);
        let later = core.clone().window(None);
        assert!(core.inner.waits(later.window()).is_some());
    }

    #[test]
    fn a_draft_written_for_a_remote_not_held_is_dropped_as_the_core_opens() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let session = format!("desk-key/{}", shaman_protocol::SessionId::new());
        drop(opened(directory.path(), &hw));
        let keep = |landing_for: serde_json::Value| {
            std::fs::write(
                directory.path().join(drafts::DRAFTS_FILE),
                serde_json::to_vec(&serde_json::json!({
                    session.clone(): {"text": "half a thought"},
                    landing(): landing_for,
                }))
                .unwrap(),
            )
            .unwrap();
        };

        keep(serde_json::json!({"text": "a new one", "remote": "desk-key"}));
        let core = opened(directory.path(), &hw);
        assert_eq!(
            core.clone().window(None).draft(session.clone()),
            Draft::default()
        );
        assert_eq!(
            core.clone().window(None).draft(landing()),
            Draft::default(),
            "the Landing's, written where it stood at a Remote not held"
        );
        drop(core);

        keep(serde_json::json!({"text": "a new one"}));
        let core = opened(directory.path(), &hw);
        assert_eq!(
            core.clone().window(None).draft(landing()).text,
            "a new one",
            "written for no Remote"
        );
    }

    #[test]
    fn a_draft_kept_under_a_recovered_identity_is_cleared_on_recovery() {
        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = opened(directory.path(), &hw);
        let _ = core.identity().unwrap();
        core.clone()
            .window(None)
            .set_draft(landing(), "half a thought".to_owned(), 0);
        core.left_front();
        drop(core);
        assert_eq!(
            opened(directory.path(), &hw)
                .window(None)
                .draft(landing())
                .text,
            "half a thought"
        );

        let fresh_hw = TestPhoneHardware::new();
        let custody = PhoneIdentityCustody::new(
            directory.path().to_string_lossy().into_owned(),
            fresh_hw.enclave.clone(),
            fresh_hw.store.clone(),
        );
        let prepared = custody.prepare_replacement().unwrap();
        custody.commit_replacement(prepared).unwrap();

        let core = opened(directory.path(), &fresh_hw);
        assert_eq!(core.clone().window(None).draft(landing()), Draft::default());
        assert!(!directory.path().join(drafts::DRAFTS_FILE).exists());
    }

    #[test]
    fn records_it_cannot_read_are_said_so_and_not_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(device::RECORD_FILE);
        std::fs::write(&path, b"{ not json").unwrap();
        let hw = TestPhoneHardware::new();
        let Err(OpenError::Failed { message }) = open(directory.path(), &hw) else {
            panic!("opened over records it cannot read, or said the key was refused");
        };
        assert!(
            message.starts_with("This phone's records could not be read"),
            "{message}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
    }

    #[test]
    fn thin_client_flushes_pending_pairing_updates_on_left_front_and_orderly_shutdown_across_restart()
     {
        use shaman_pairing::{
            DirectAddressPolicy, DirectHostname, DirectHostnameOffer, DirectIpEndpoint,
            DirectIpOffer, DirectListenerOffer, DirectPorts, IpProvenance, PairingProtocol,
            PairingUpdate, StagedDirectWay, StagedWay, StoredDirectWays, StoredListenerState,
            TransportSupport,
        };
        use shaman_protocol::{PeerCapability, PeerGrant, PostureCeiling, Way};

        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let policy = DirectAddressPolicy::STANDARD;
        let server_pin = Fingerprint::from_bytes([0x77; 32]);
        let manual_ip: std::net::SocketAddr = "203.0.113.42:8443".parse().unwrap();
        let auto_ip: std::net::SocketAddr = "198.51.100.15:7443".parse().unwrap();
        let cfg_host = DirectHostnameOffer::new(
            DirectHostname::parse_exact("PhonePeer.Example").unwrap(),
            DirectPorts::from_tcp(7443).unwrap(),
        );

        // Configure a very long store_interval (60 s) so persistence relies
        // strictly on explicit `left_front` and orderly `Drop` flushing.
        let mut timings = CoreTimings::default();
        timings.redeemer.told_relays_store_interval = std::time::Duration::from_secs(60);

        let core = ThinClient::open_with(
            directory.path().to_string_lossy().into_owned(),
            hw.enclave.clone(),
            hw.store.clone(),
            None,
            timings,
        )
        .unwrap();
        let _ = core.identity().unwrap();

        let direct_ways = StoredDirectWays::from_staged_ways(
            &[StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: manual_ip.ip(),
                ports: DirectPorts::from_tcp(8443).unwrap(),
                provenance: IpProvenance::Manual,
            }))],
            policy,
        );
        let mut stored = shaman_pairing::StoredRemote {
            remote: shaman_protocol::Remote {
                edit_revision: Default::default(),
                name: "workstation".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![
                    Way::Direct(manual_ip),
                    Way::Relay("https://relay.example.com".to_owned()),
                ],
                status: shaman_protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: vec![Way::Direct(manual_ip)],
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways,
        };
        core.inner
            .redeemer
            .change_remotes(|remotes| {
                remotes.push(stored.clone());
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));

        // Apply update #1 (Open with automatic IP + configured hostname) and
        // flush via `left_front` (iOS backgrounding).
        let client = core
            .runtime()
            .block_on(core.inner.redeemer.staged_pairing_client(&stored))
            .unwrap_or_else(|e| panic!("{}", e.message));
        let mut fence = core
            .inner
            .redeemer
            .begin_update_stream(&stored, &client)
            .unwrap();
        let upd_open = PairingUpdate {
            direct: DirectListenerOffer::Open {
                addresses: vec![DirectIpOffer::from_socket_addr(auto_ip, policy).unwrap()],
                hostnames: vec![cfg_host.clone()],
            },
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        core.runtime().block_on(async {
            core.inner.redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &upd_open,
                PairingProtocol::CURRENT.version,
            );
        });
        core.left_front();

        let after_left_front: Vec<shaman_pairing::StoredRemote> =
            shaman_pairing::read_records(&directory.path().join(shaman_pairing::REMOTES_FILE))
                .unwrap();
        assert_eq!(after_left_front.len(), 1);
        assert_eq!(
            after_left_front[0].direct_ways.configured_hostnames,
            vec![cfg_host]
        );
        assert_eq!(after_left_front[0].direct_ways.manual_ips.len(), 1);
        assert_eq!(after_left_front[0].direct_ways.automatic_ips.len(), 1);

        // Apply update #2 (Closed -> suspends even manual direct ways) and rely
        // strictly on orderly `Drop for ThinClient` to flush before restart!
        let upd_closed = PairingUpdate {
            direct: DirectListenerOffer::Closed,
            relays: vec!["https://relay.example.com".to_owned()],
            offer: None,
            grant: PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask).into(),
            discovery_secret: None,
            transport_support: TransportSupport::empty(),
            network_sharing: None,
        };
        core.runtime().block_on(async {
            core.inner.redeemer.apply_staged_pairing_update(
                &mut stored,
                &mut fence,
                &upd_closed,
                PairingProtocol::CURRENT.version,
            );
        });
        drop(client);
        drop(core);

        // Cold restart of ThinClient loads the flushed Closed suspension and
        // preserved manual direct way from `remotes.json`!
        let reopened = ThinClient::open_with(
            directory.path().to_string_lossy().into_owned(),
            hw.enclave.clone(),
            hw.store.clone(),
            None,
            timings,
        )
        .unwrap();
        let reloaded = reopened
            .inner
            .redeemer
            .stored_remote("workstation")
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(
            reloaded.direct_ways.listener_state,
            StoredListenerState::Closed
        );
        assert!(reloaded.direct_ways_suspended());
        assert_eq!(reloaded.direct_ways.manual_ips.len(), 1);
        assert!(reloaded.direct_ways.automatic_ips.is_empty());
        assert!(
            reloaded
                .dialling_order(policy)
                .iter()
                .all(|w| !matches!(w, Way::Direct(_)))
        );
    }

    #[test]
    fn lan_discovery_staged_gate_matching_confinement_malformed_hints_and_lifecycle() {
        use shaman_identity::Fingerprint;
        use shaman_pairing::{
            DirectAddressPolicy, DirectIpEndpoint, DirectPorts, DiscoveryApplyOutcome,
            IpProvenance, StagedDirectWay, StagedWay, StoredDirectWays,
            discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
        };
        use shaman_protocol::Way;
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = ThinClient::open_with(
            directory.path().to_string_lossy().into_owned(),
            hw.enclave.clone(),
            hw.store.clone(),
            None,
            CoreTimings::default(),
        )
        .unwrap();

        // 1. Live default keeps LAN discovery staged OFF until #1177 cutover.
        let initial = core.lan_discovery_directive();
        assert!(!initial.should_browse);
        assert_eq!(initial.service_type, BONJOUR_SERVICE_TYPE);
        assert_eq!(initial.permission, LanDiscoveryPermission::Unknown);

        // 2. Pair a synthetic Remote with a private discovery secret in Rust.
        let server_pin = Fingerprint::from_bytes([0x42; 32]);
        let secret = DiscoverySecret::from_bytes([0x7A; 32]);
        let policy = DirectAddressPolicy::default();
        let saved_ip: SocketAddr = "192.168.10.20:7777".parse().unwrap();
        let direct_ways = StoredDirectWays::from_staged_ways(
            &[StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                ip: saved_ip.ip(),
                ports: DirectPorts::from_tcp(7777).unwrap(),
                provenance: IpProvenance::Automatic,
            }))],
            policy,
        );
        let stored = shaman_pairing::StoredRemote {
            remote: shaman_protocol::Remote {
                edit_revision: Default::default(),
                name: "studio".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![
                    Way::Direct(saved_ip),
                    Way::Relay("https://relay.example.com".to_owned()),
                ],
                status: shaman_protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways,
        };
        core.inner
            .redeemer
            .change_remotes(|remotes| {
                remotes.push(stored.clone());
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));
        let commit_response = shaman_pairing::EnrollmentResponse {
            hostname: "studio".to_owned(),
            protocol_version: PairingProtocol::CURRENT.version,
            grant: shaman_protocol::PeerGrant::new(
                [shaman_protocol::PeerCapability::SessionsRead],
                shaman_protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret.clone()),
            serving_share: None,
            network_sharing: None,
            server_retained_identity: false,
        };
        assert_eq!(
            core.inner.redeemer.apply_staged_commit_discovery(
                &stored,
                core.inner.redeemer.identity_epoch(),
                core.inner.redeemer.next_discovery_update_seq(),
                &commit_response,
            ),
            DiscoveryApplyOutcome::Applied
        );

        // With an eligible Remote and foreground active, Phase 1 cutover enables browsing by default.
        core.came_to_front();
        let d_active = core.lan_discovery_directive();
        assert!(d_active.should_browse);
        let gen1 = d_active.browse_generation;

        // Disabling via set_lan_discovery_staged_enabled(false) stops browsing cleanly, and re-enabling resumes.
        assert!(!core.set_lan_discovery_staged_enabled(false).should_browse);
        let d_active = core.set_lan_discovery_staged_enabled(true);
        assert!(d_active.should_browse);
        assert!(d_active.browse_generation > gen1);
        let gen1 = d_active.browse_generation;

        // 4. Match before resolve: valid instance matches (case-insensitively),
        //    unpaired/random instance returns NoMatch, interface 0 returns NoMatch,
        //    stale generation returns StaleOrInactive.
        let valid_instance = DiscoveryInstance::for_announcement(
            &secret,
            &server_pin,
            DiscoveryNonce::from_bytes([0x11; 16]),
        )
        .encode();
        let wrong_secret_instance = DiscoveryInstance::for_announcement(
            &DiscoverySecret::from_bytes([0x99; 32]),
            &server_pin,
            DiscoveryNonce::from_bytes([0x22; 16]),
        )
        .encode();

        assert_eq!(
            core.match_lan_discovery_instance(
                valid_instance.to_ascii_uppercase(),
                14,
                "en0".to_owned(),
                gen1,
            ),
            LanMatchDecision::Match
        );
        assert_eq!(
            core.match_lan_discovery_instance(
                wrong_secret_instance.clone(),
                14,
                "en0".to_owned(),
                gen1,
            ),
            LanMatchDecision::NoMatch
        );
        assert_eq!(
            core.match_lan_discovery_instance(
                "not-a-valid-shaman-instance".to_owned(),
                14,
                "en0".to_owned(),
                gen1,
            ),
            LanMatchDecision::NoMatch
        );
        assert_eq!(
            core.match_lan_discovery_instance(valid_instance.clone(), 0, "en0".to_owned(), gen1),
            LanMatchDecision::NoMatch
        );
        assert_eq!(
            core.match_lan_discovery_instance(
                valid_instance.clone(),
                14,
                "en0".to_owned(),
                gen1.saturating_sub(1),
            ),
            LanMatchDecision::StaleOrInactive
        );

        // 5. Route confinement & malformed hints validation in Rust:
        let en0 = LanInterface {
            index: 14,
            name: "en0".to_owned(),
            on_link_prefixes: vec![LanInterfacePrefix {
                address: "192.168.10.5".to_owned(),
                prefix_len: 24,
            }],
        };

        // Uncertain confinement (missing prefixes or /0 default route only) -> rejected.
        let uncertain = core.report_lan_discovery_resolved(LanResolvedService {
            instance_name: valid_instance.clone(),
            tcp_port: 8443,
            txt_records: Vec::new(),
            addresses: vec!["192.168.10.55".to_owned()],
            interface: LanInterface {
                index: 14,
                name: "en0".to_owned(),
                on_link_prefixes: vec![LanInterfacePrefix {
                    address: "0.0.0.0".to_owned(),
                    prefix_len: 0,
                }],
            },
            ttl_seconds: 120,
            browse_generation: gen1,
        });
        assert_eq!(
            uncertain.status,
            LanIngestStatus::RejectedUncertainConfinement
        );
        assert_eq!(uncertain.admitted_count, 0);

        // Zero TCP port -> rejected.
        let zero_port = core.report_lan_discovery_resolved(LanResolvedService {
            instance_name: valid_instance.clone(),
            tcp_port: 0,
            txt_records: Vec::new(),
            addresses: vec!["192.168.10.55".to_owned()],
            interface: en0.clone(),
            ttl_seconds: 120,
            browse_generation: gen1,
        });
        assert_eq!(zero_port.status, LanIngestStatus::RejectedZeroPort);

        // Off-link + link-local + malformed IP strings -> all filtered out -> NoEligibleOnLinkAddresses.
        let off_link = core.report_lan_discovery_resolved(LanResolvedService {
            instance_name: valid_instance.clone(),
            tcp_port: 8443,
            txt_records: Vec::new(),
            addresses: vec![
                "10.20.30.40".to_owned(),
                "169.254.1.5".to_owned(),
                "fe80::1".to_owned(),
                "not-an-ip".to_owned(),
            ],
            interface: en0.clone(),
            ttl_seconds: 120,
            browse_generation: gen1,
        });
        assert_eq!(
            off_link.status,
            LanIngestStatus::RejectedNoEligibleOnLinkAddresses
        );
        assert_eq!(off_link.skipped_ineligible_or_off_link_count, 4);

        // Malformed TXT `q` hint + unknown TXT key + mixed valid/invalid IPs:
        // TCP candidate MUST still be admitted with `udp: None`!
        let admitted = core.report_lan_discovery_resolved(LanResolvedService {
            instance_name: valid_instance.clone(),
            tcp_port: 8443,
            txt_records: vec![
                LanTxtEntry {
                    key: "q".to_owned(),
                    value: Some(b"not-a-port".to_vec()),
                },
                LanTxtEntry {
                    key: "unknown".to_owned(),
                    value: Some(b"ignored".to_vec()),
                },
            ],
            addresses: vec![
                "192.168.10.55".to_owned(),
                "10.0.0.99".to_owned(),
                "garbage".to_owned(),
            ],
            interface: en0.clone(),
            ttl_seconds: 120,
            browse_generation: gen1,
        });
        assert_eq!(admitted.status, LanIngestStatus::Admitted);
        assert_eq!(admitted.admitted_count, 1);
        assert_eq!(admitted.changed_remote_count, 1);
        assert_eq!(admitted.skipped_ineligible_or_off_link_count, 2);

        let cached = core.inner.redeemer.fresh_lan_candidates_for(&stored);
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].ip, IpAddr::V4(Ipv4Addr::new(192, 168, 10, 55)));
        assert_eq!(cached[0].ports.tcp.get(), 8443);
        assert_eq!(cached[0].ports.udp, None);
        assert_eq!(cached[0].interface_index, 14);
        assert_eq!(cached[0].interface_name, "en0");

        // Memory-only invariant: `remotes.json` MUST NOT contain the discovered IP!
        let persisted: Vec<shaman_pairing::StoredRemote> =
            shaman_pairing::read_records(&directory.path().join(shaman_pairing::REMOTES_FILE))
                .unwrap();
        let persisted_json = serde_json::to_string(&persisted).unwrap();
        assert!(!persisted_json.contains("192.168.10.55"));

        // 6. Overlay alone (`came_to_front` while already foreground) does NOT evict cache or bump generation.
        core.came_to_front();
        assert_eq!(core.lan_discovery_directive().browse_generation, gen1);
        assert_eq!(
            core.inner.redeemer.fresh_lan_candidates_for(&stored).len(),
            1
        );

        // 7. Same-address wake invalidates transient LAN cache and bumps generation.
        let d_wake = core.note_system_wake();
        assert!(d_wake.should_browse);
        assert!(d_wake.browse_generation > gen1);
        assert!(
            core.inner
                .redeemer
                .fresh_lan_candidates_for(&stored)
                .is_empty()
        );

        // Stale callback from `gen1` is rejected after wake.
        let stale = core.report_lan_discovery_resolved(LanResolvedService {
            instance_name: valid_instance.clone(),
            tcp_port: 8443,
            txt_records: Vec::new(),
            addresses: vec!["192.168.10.55".to_owned()],
            interface: en0.clone(),
            ttl_seconds: 120,
            browse_generation: gen1,
        });
        assert_eq!(stale.status, LanIngestStatus::RejectedStaleGeneration);

        // 8. Identical consecutive NetworkPathUpdate is a strict no-op (no eviction/bump),
        //    whereas VPN / interface_signature / has_path changes evict cache & bump generation.
        let gen_wake = d_wake.browse_generation;
        core.network_path_updated(NetworkPathUpdate::simple(true, "en0:14:wifi", false));
        assert_eq!(
            core.lan_discovery_directive().browse_generation,
            gen_wake,
            "initial satisfied path snapshot does not spuriously bump generation"
        );
        assert_eq!(
            core.report_lan_discovery_resolved(LanResolvedService {
                instance_name: valid_instance.clone(),
                tcp_port: 8443,
                txt_records: vec![LanTxtEntry {
                    key: "q".to_owned(),
                    value: Some(b"9443".to_vec()),
                }],
                addresses: vec!["192.168.10.55".to_owned()],
                interface: en0.clone(),
                ttl_seconds: 2100,
                browse_generation: gen_wake,
            })
            .status,
            LanIngestStatus::Admitted
        );
        // Live candidate with 35-minute TTL survives past 120 s!
        let now = tokio::time::Instant::now();
        let after_180s = core
            .inner
            .redeemer
            .fresh_lan_candidates_for_at(&stored, now + Duration::from_secs(180));
        assert_eq!(after_180s.len(), 1);
        assert_eq!(
            after_180s[0].ports.udp.map(std::num::NonZeroU16::get),
            Some(9443)
        );
        // Identical path snapshot MUST NOT evict cache or bump browse_generation!
        core.network_path_updated(NetworkPathUpdate::simple(true, "en0:14:wifi", false));
        assert_eq!(core.lan_discovery_directive().browse_generation, gen_wake);
        assert_eq!(
            core.inner.redeemer.fresh_lan_candidates_for(&stored).len(),
            1
        );
        // Changing has_vpn (VPN turned on while still satisfied) MUST invalidate & bump generation.
        core.network_path_updated(NetworkPathUpdate::simple(
            true,
            "en0:14:wifi,utun3:22:other",
            true,
        ));
        let d_vpn = core.lan_discovery_directive();
        assert!(d_vpn.should_browse);
        assert!(d_vpn.browse_generation > gen_wake);
        assert!(
            core.inner
                .redeemer
                .fresh_lan_candidates_for(&stored)
                .is_empty()
        );

        // Explicit short TTL expires strictly after its TTL window.
        assert_eq!(
            core.report_lan_discovery_resolved(LanResolvedService {
                instance_name: valid_instance.clone(),
                tcp_port: 8443,
                txt_records: Vec::new(),
                addresses: vec!["192.168.10.55".to_owned()],
                interface: en0.clone(),
                ttl_seconds: 2,
                browse_generation: d_vpn.browse_generation,
            })
            .status,
            LanIngestStatus::Admitted
        );
        assert!(
            core.inner
                .redeemer
                .fresh_lan_candidates_for_at(
                    &stored,
                    tokio::time::Instant::now() + Duration::from_secs(3)
                )
                .is_empty()
        );

        // 9. Confirmed local network permission denial stops browsing, rejects resolution,
        //    and leaves Relay / other ways intact!
        let d_denied = core.report_lan_discovery_permission(LanDiscoveryPermission::Denied);
        assert!(!d_denied.should_browse);
        assert_eq!(d_denied.permission, LanDiscoveryPermission::Denied);
        assert_eq!(
            core.match_lan_discovery_instance(
                valid_instance.clone(),
                14,
                "en0".to_owned(),
                d_denied.browse_generation,
            ),
            LanMatchDecision::StaleOrInactive
        );
        // Saved Relay way on the Remote remains untouched for non-LAN reachability.
        let reloaded = core
            .inner
            .redeemer
            .stored_remote("studio")
            .unwrap_or_else(|e| panic!("{}", e.message));
        assert!(
            reloaded
                .dialling_order(policy)
                .iter()
                .any(|w| matches!(w, Way::Relay(_)))
        );

        // 10. Last background transition -> return to front resets Denied -> Unknown so iOS re-checks!
        core.left_front();
        assert!(!core.lan_discovery_directive().should_browse);
        core.came_to_front();
        let d_returned = core.lan_discovery_directive();
        assert_eq!(d_returned.permission, LanDiscoveryPermission::Unknown);
        assert!(d_returned.should_browse);

        // 11. Goodbye removal fenced by generation.
        let gen_ret = d_returned.browse_generation;
        assert_eq!(
            core.report_lan_discovery_resolved(LanResolvedService {
                instance_name: valid_instance.clone(),
                tcp_port: 8443,
                txt_records: Vec::new(),
                addresses: vec!["192.168.10.55".to_owned()],
                interface: en0,
                ttl_seconds: 120,
                browse_generation: gen_ret,
            })
            .status,
            LanIngestStatus::Admitted
        );
        // Stale removal does nothing.
        assert_eq!(
            core.report_lan_discovery_removed(valid_instance.clone(), 14, gen_ret - 1),
            0
        );
        assert_eq!(
            core.inner.redeemer.fresh_lan_candidates_for(&stored).len(),
            1
        );
        // Current-generation removal evicts it cleanly.
        assert_eq!(
            core.report_lan_discovery_removed(valid_instance, 14, gen_ret),
            1
        );
        assert!(
            core.inner
                .redeemer
                .fresh_lan_candidates_for(&stored)
                .is_empty()
        );
    }

    #[test]
    fn lan_discovery_isolates_overlapping_subnets_and_stops_when_last_remote_goes() {
        use shaman_identity::Fingerprint;
        use shaman_pairing::{
            DirectAddressPolicy, DirectIpEndpoint, DirectPorts, DiscoveryApplyOutcome,
            IpProvenance, StagedDirectWay, StagedWay, StoredDirectWays,
            discovery::{DiscoveryInstance, DiscoveryNonce, DiscoverySecret},
        };
        use shaman_protocol::Way;
        use std::net::SocketAddr;

        struct RecordingDirectiveListener(Mutex<Vec<LanDiscoveryDirective>>);
        impl LanDiscoveryListener for RecordingDirectiveListener {
            fn changed(&self, directive: LanDiscoveryDirective) {
                self.0.lock().unwrap().push(directive);
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let hw = TestPhoneHardware::new();
        let core = ThinClient::open_with(
            directory.path().to_string_lossy().into_owned(),
            hw.enclave.clone(),
            hw.store.clone(),
            None,
            CoreTimings::default(),
        )
        .unwrap();

        let listener = Arc::new(RecordingDirectiveListener(Mutex::new(Vec::new())));
        let _sub = core.watch_lan_discovery(listener.clone());

        let server_pin = Fingerprint::from_bytes([0x51; 32]);
        let secret = DiscoverySecret::from_bytes([0x61; 32]);
        let policy = DirectAddressPolicy::default();
        let saved_ip: SocketAddr = "192.168.10.20:7777".parse().unwrap();
        let stored = shaman_pairing::StoredRemote {
            remote: shaman_protocol::Remote {
                edit_revision: Default::default(),
                name: "lab".to_owned(),
                fingerprint: server_pin.to_hex(),
                ways: vec![Way::Direct(saved_ip)],
                status: shaman_protocol::RemoteStatus::Available,
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            },
            server_pin,
            answered: Vec::new(),
            generation: 1,
            offer: None,
            uncommitted: false,
            direct_ways: StoredDirectWays::from_staged_ways(
                &[StagedWay::Direct(StagedDirectWay::Ip(DirectIpEndpoint {
                    ip: saved_ip.ip(),
                    ports: DirectPorts::from_tcp(7777).unwrap(),
                    provenance: IpProvenance::Automatic,
                }))],
                policy,
            ),
        };
        core.inner
            .redeemer
            .change_remotes(|remotes| {
                remotes.push(stored.clone());
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{}", e.message));
        let commit_response = shaman_pairing::EnrollmentResponse {
            hostname: "lab".to_owned(),
            protocol_version: PairingProtocol::CURRENT.version,
            grant: shaman_protocol::PeerGrant::new(
                [shaman_protocol::PeerCapability::SessionsRead],
                shaman_protocol::PostureCeiling::Ask,
            )
            .into(),
            discovery_secret: Some(secret.clone()),
            serving_share: None,
            network_sharing: None,
            server_retained_identity: false,
        };
        assert_eq!(
            core.inner.redeemer.apply_staged_commit_discovery(
                &stored,
                core.inner.redeemer.identity_epoch(),
                core.inner.redeemer.next_discovery_update_seq(),
                &commit_response,
            ),
            DiscoveryApplyOutcome::Applied
        );

        core.came_to_front();
        let d = core.set_lan_discovery_staged_enabled(true);
        assert!(d.should_browse);
        let browse_gen = d.browse_generation;

        // Overlapping 192.168.10.0/24 on en0 (14) and en1 (15) stay isolated.
        let instance_a = DiscoveryInstance::for_announcement(
            &secret,
            &server_pin,
            DiscoveryNonce::from_bytes([0x31; 16]),
        )
        .encode();
        let instance_b = DiscoveryInstance::for_announcement(
            &secret,
            &server_pin,
            DiscoveryNonce::from_bytes([0x32; 16]),
        )
        .encode();

        let en0 = LanInterface {
            index: 14,
            name: "en0".to_owned(),
            on_link_prefixes: vec![LanInterfacePrefix {
                address: "192.168.10.2".to_owned(),
                prefix_len: 24,
            }],
        };
        let en1 = LanInterface {
            index: 15,
            name: "en1".to_owned(),
            on_link_prefixes: vec![LanInterfacePrefix {
                address: "192.168.10.3".to_owned(),
                prefix_len: 24,
            }],
        };
        assert_eq!(
            core.report_lan_discovery_resolved(LanResolvedService {
                instance_name: instance_a,
                tcp_port: 8443,
                txt_records: Vec::new(),
                addresses: vec!["192.168.10.55".to_owned()],
                interface: en0,
                ttl_seconds: 120,
                browse_generation: browse_gen,
            })
            .status,
            LanIngestStatus::Admitted
        );
        assert_eq!(
            core.report_lan_discovery_resolved(LanResolvedService {
                instance_name: instance_b,
                tcp_port: 8443,
                txt_records: Vec::new(),
                addresses: vec!["192.168.10.55".to_owned()],
                interface: en1,
                ttl_seconds: 120,
                browse_generation: browse_gen,
            })
            .status,
            LanIngestStatus::Admitted
        );
        assert_eq!(
            core.inner.redeemer.fresh_lan_candidates_for(&stored).len(),
            2
        );

        // Removing en0 on Redeemer evicts ONLY en0's candidate, leaving en1's intact.
        assert_eq!(core.inner.redeemer.on_interface_removed(14), 1);
        let remaining = core.inner.redeemer.fresh_lan_candidates_for(&stored);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].interface_index, 15);

        // Removing the last paired Remote immediately disables browsing (never
        // acting as an unpaired-device picker).
        core.inner
            .redeemer
            .delete_remote("lab")
            .unwrap_or_else(|e| panic!("{}", e.message));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while core.lan_discovery_directive().should_browse && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let after_delete = core.lan_discovery_directive();
        assert!(!after_delete.should_browse);
        assert!(!listener.0.lock().unwrap().is_empty());
    }
}
