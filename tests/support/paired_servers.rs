//! Servers paired in-process over this machine's loopback, speaking mutual-key
//! TLS to one another exactly as two machines' Servers do (ADR-0017): a
//! Serving Server, and the Servers that redeemed an Invite from it and so are
//! its Peers. Each hosts a controlled Provider double, runs by the
//! [`ServerTimings`] its test gives it — millisecond-scale, so nothing waits
//! out a production delay — and can be stopped and started again on its own
//! data. A Serving Server is reached by way of an [`ObservedTcpProxy`] its
//! test can take offline, stall, or turn toward the same Server started again
//! on another port.
//!
//! What a Peer asks of the Serving Server travels the way a paired Server's
//! own requests do: through that Peer's `/v1/remotes/{name}` proxy, over the
//! Pairing, and into the Serving listener, which names and proves the Peer
//! it authenticated to the Serving Server's own Session API. So a test asking
//! through one Peer and then another sees the Serving Server tell them apart
//! as it tells two machines apart (ADR-0095).

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use shaman::managed_client::{ManagedClient, ManagedClientConfig};
use shaman::protocol::{
    IssueInviteRequest, IssuedInvite, ModelAvailability, ModelDescriptor, ModelId, Peer, PeerGrant,
    PeerGrantPreset, PostureCeiling, ProviderId, RedeemInviteRequest, Remote, RuntimeDescriptor,
    SettingMutation, UpdatePeerRequest, Way,
};
use shaman::source_control::GitSourceControl;

use super::enabled_server::{PairingProtocol, RunningServer, ServerConfig, ServerTimings};
use super::observed_tcp_proxy::ObservedTcpProxy;
use super::provider::{ControlledProvider, ControlledProviderRuntime};
use super::serving_connection::identity_in;

/// The name each Peer started by [`PairedServers`] knows the Serving Server
/// by.
pub const REMOTE: &str = "studio";

/// The Models the Claude double each Server hosts offers: Opus, its
/// default, and Haiku.
pub fn claude_models() -> Vec<ModelDescriptor> {
    let model = |id: &str, name: &str, is_default: bool| ModelDescriptor {
        provider: ProviderId::new("claude"),
        id: ModelId::new(id),
        display_name: name.to_owned(),
        description: String::new(),
        is_default,
        availability: ModelAvailability::Available,
        options: Vec::new(),
        details: Default::default(),
    };
    vec![model("opus", "Opus", true), model("haiku", "Haiku", false)]
}

/// One Server under test: its running process, the Provider double it hosts,
/// and what it needs to be started again on the same data.
pub struct HostedServer {
    server: RunningServer,
    /// The Provider double it hosts, whose starts and Turns the test drives.
    pub provider: ControlledProvider,
    runtime: Arc<ControlledProviderRuntime>,
    config: ServerConfig,
    timings: ServerTimings,
    hosted: (ProviderId, Vec<ModelDescriptor>),
    /// The configuration its Git is given, where not the machine's own.
    git_configuration: Option<PathBuf>,
    /// Where its Peers dial it, once it Serves.
    route: Option<ObservedTcpProxy>,
    /// The directories it keeps its state and its Config Documents in, and
    /// one more its tests may work in.
    directories: [tempfile::TempDir; 3],
}

impl HostedServer {
    /// A Server for `channel` hosting the Claude double, running by
    /// `timings`.
    pub async fn start(channel: &str, timings: ServerTimings) -> Self {
        Self::start_hosting(
            channel,
            timings,
            (ProviderId::new("claude"), claude_models()),
        )
        .await
    }

    /// A Server for `channel` hosting a double of the Provider `hosted`
    /// names, offering the Models it gives.
    pub async fn start_hosting(
        channel: &str,
        timings: ServerTimings,
        hosted: (ProviderId, Vec<ModelDescriptor>),
    ) -> Self {
        Self::start_with(channel, timings, hosted, None).await
    }

    /// A Server as [`Self::start`] starts one, its Git configured by the
    /// file `git_configuration` in place of this machine's own.
    pub async fn start_with_git_configuration(
        channel: &str,
        timings: ServerTimings,
        git_configuration: &Path,
    ) -> Self {
        let hosted = (ProviderId::new("claude"), claude_models());
        Self::start_with(channel, timings, hosted, Some(git_configuration.to_owned())).await
    }

    async fn start_with(
        channel: &str,
        timings: ServerTimings,
        hosted: (ProviderId, Vec<ModelDescriptor>),
        git_configuration: Option<PathBuf>,
    ) -> Self {
        let state = tempfile::tempdir().expect("create the Server's state directory");
        let config_root = tempfile::tempdir().expect("create the Server's config directory");
        let workspace = tempfile::tempdir().expect("create a directory the Server's tests work in");
        let config = ServerConfig::new(state.path(), channel.to_owned())
            .expect("configure the Server")
            .with_config_dir(config_root.path());
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            ..timings
        }
        .with_loopback_direct_ways();
        let (server, provider, runtime) =
            Self::spawn(&config, &timings, &hosted, git_configuration.as_deref()).await;
        Self {
            server,
            provider,
            runtime,
            config,
            timings,
            hosted,
            git_configuration,
            route: None,
            directories: [state, config_root, workspace],
        }
    }

    async fn spawn(
        config: &ServerConfig,
        timings: &ServerTimings,
        (provider, models): &(ProviderId, Vec<ModelDescriptor>),
        git_configuration: Option<&Path>,
    ) -> (
        RunningServer,
        ControlledProvider,
        Arc<ControlledProviderRuntime>,
    ) {
        let (runtime, controlled) =
            ControlledProvider::with_provider(provider.clone(), models.clone());
        // How soon Git answers is the machine's, and no test's of these.
        let mut git = GitSourceControl::default().with_timeout(Duration::from_secs(60));
        if let Some(configuration) = git_configuration {
            git = git.with_configuration_file(configuration);
        }
        let server = super::enabled_server::spawn_with_source_control(
            config.clone(),
            vec![runtime.clone()],
            timings.clone(),
            Arc::new(git),
        )
        .await
        .expect("spawn the Server");
        (server, controlled, runtime)
    }

    pub fn descriptor(&self) -> RuntimeDescriptor {
        self.server.descriptor().clone()
    }

    pub fn server(&self) -> &RunningServer {
        &self.server
    }

    /// The runtime its Provider double is hosted by.
    pub fn runtime(&self) -> &Arc<ControlledProviderRuntime> {
        &self.runtime
    }

    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// The directory its Clients find it beneath.
    pub fn state_base(&self) -> &Path {
        self.directories[0].path()
    }

    /// The directory its Config Documents are in.
    pub fn config_root(&self) -> &Path {
        self.directories[1].path()
    }

    /// A directory its tests may work in, which outlives a restart.
    pub fn workspace(&self) -> &Path {
        self.directories[2].path()
    }

    /// Where its Peers dial it: present once it Serves.
    pub fn route(&self) -> &ObservedTcpProxy {
        self.route.as_ref().expect("the Server Serves")
    }

    /// Where its Peers dial it, to take offline or stall.
    pub fn route_mut(&mut self) -> &mut ObservedTcpProxy {
        self.route.as_mut().expect("the Server Serves")
    }

    /// The key it Serves by and is a Peer by, once it has done either.
    pub fn identity(&self) -> shaman_identity::IdentitySigner {
        identity_in(self.config.data_dir())
    }

    /// A Client attached to it, which tries a Remote it reads through it again
    /// at the pace of a test.
    pub async fn client(&self) -> ManagedClient {
        let config = ManagedClientConfig::new(self.state_base(), self.config.channel())
            .expect("configure the Client")
            .with_recovery_backoff(Duration::from_millis(5), Duration::from_millis(25));
        ManagedClient::connect(config)
            .await
            .expect("attach the Client")
    }

    /// Changes one of its Settings, as its user would.
    pub async fn mutate_setting(&self, mutation: SettingMutation) {
        mutate_setting_of(&self.descriptor(), mutation).await;
    }

    /// Has it Serve on this machine's loopback, at whatever port is free,
    /// reached by way of a route that outlives a restart.
    pub async fn serve(&mut self) {
        self.open_serving().await;
        let address = self.server.serving_address().expect("the Server Serves");
        self.route = Some(ObservedTcpProxy::start(address).await);
    }

    async fn open_serving(&self) {
        open_serving_of(&self.descriptor()).await;
    }

    /// An Invite to it, offering its route and granting all there is to: what
    /// a Peer is refused has tests of its own.
    pub async fn invite(&self) -> String {
        self.invite_granting(PeerGrantPreset::Full.grant()).await
    }

    /// An Invite to it, offering its route and granting `grant`.
    pub async fn invite_granting(&self, grant: PeerGrant) -> String {
        invite_to(&self.descriptor(), self.route().address, grant).await
    }

    /// Pairs it with `serving`, redeeming an Invite from it and knowing it as
    /// `name`, and answers the Remote it then knows.
    pub async fn pair_with(&self, serving: &HostedServer, name: &str) -> Remote {
        self.redeem(serving.invite().await, name).await
    }

    /// Redeems `invite`, knowing the Server it is to as `name`, and answers
    /// the Remote it then knows.
    pub async fn redeem(&self, invite: String, name: &str) -> Remote {
        let remote: Remote = super::loopback_client()
            .post(format!("{}/v1/pairing/remotes", self.descriptor().base_url))
            .bearer_auth(&self.descriptor().token)
            .json(&RedeemInviteRequest {
                invite: invite.into(),
                name: Some(name.to_owned()),
                ways: Vec::new(),
                pair_back: false,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .send()
            .await
            .expect("redeem the Invite")
            .error_for_status()
            .expect("the Pairing forms")
            .json()
            .await
            .expect("decode the Remote");
        assert_eq!(remote.name, name);
        remote
    }

    /// The Peers it Serves, as it lists them.
    pub async fn peers(&self) -> Vec<Peer> {
        super::loopback_client()
            .get(format!("{}/v1/pairing/peers", self.descriptor().base_url))
            .bearer_auth(&self.descriptor().token)
            .send()
            .await
            .expect("list the Peers")
            .error_for_status()
            .expect("the Peers are listed")
            .json()
            .await
            .expect("decode the Peers")
    }

    /// Asks its own Session API `method` `path`, carrying `body` where one is
    /// given, as one of its own Clients does.
    pub async fn ask(
        &self,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> reqwest::Response {
        let descriptor = self.descriptor();
        let mut request = super::loopback_client()
            .request(method, format!("{}{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token);
        if let Some(body) = body {
            request = request.json(body);
        }
        request.send().await.expect("ask the Server")
    }

    /// Asks the Remote it knows as `remote` `method` `path`, carrying `body`
    /// where one is given, as this Server carries its own requests there:
    /// over the Pairing, as the Peer it is there.
    pub async fn ask_remote(
        &self,
        remote: &str,
        method: Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> reqwest::Response {
        self.ask(method, &format!("/v1/remotes/{remote}{path}"), body)
            .await
    }

    /// The same Server stopped and started again on its own data, by the
    /// timings it ran by, Serving again where it Served, reached by way of
    /// the route it was.
    pub async fn restart(self) -> Self {
        self.restart_with(|_| {}).await
    }

    /// The same Server stopped and started again as [`Self::restart`] starts
    /// it, speaking `protocol` across its Pairings from then on: as it would
    /// once updated to, or taken back to, another release.
    pub async fn restart_speaking(mut self, protocol: PairingProtocol) -> Self {
        self.timings.pairing_protocol = protocol;
        self.restart().await
    }

    /// The same Server stopped, its data directory `meanwhile` handed while
    /// it is stopped, and started again as [`Self::restart`] starts it.
    pub async fn restart_with(self, meanwhile: impl FnOnce(&Path)) -> Self {
        let Self {
            server,
            config,
            timings,
            hosted,
            git_configuration,
            route,
            directories,
            ..
        } = self;
        server.shutdown().await.expect("stop the Server");
        meanwhile(config.data_dir());
        let (server, provider, runtime) =
            Self::spawn(&config, &timings, &hosted, git_configuration.as_deref()).await;
        let restarted = Self {
            server,
            provider,
            runtime,
            config,
            timings,
            hosted,
            git_configuration,
            route,
            directories,
        };
        if let Some(route) = &restarted.route {
            route.retarget(
                restarted
                    .server
                    .serving_address()
                    .expect("the Server Serves again"),
            );
        }
        restarted
    }

    pub async fn shutdown(self) {
        self.server.shutdown().await.expect("shut down the Server");
    }

    /// Stops it, answering how its stop went rather than requiring it went
    /// cleanly.
    pub async fn stopped(self) -> anyhow::Result<()> {
        self.server.shutdown().await
    }
}

/// Changes one of the Settings of the Server `descriptor` describes, as its
/// user would.
async fn mutate_setting_of(descriptor: &RuntimeDescriptor, mutation: SettingMutation) {
    super::loopback_client()
        .post(format!("{}/v1/settings", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&mutation)
        .send()
        .await
        .expect("mutate a Setting")
        .error_for_status()
        .expect("the mutation is accepted");
}

/// Has the Server `descriptor` describes Serve on this machine's loopback, at
/// whatever port is free.
async fn open_serving_of(descriptor: &RuntimeDescriptor) {
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        },
        SettingMutation::ServingEnabled { value: Some(true) },
    ] {
        mutate_setting_of(descriptor, mutation).await;
    }
}

/// An Invite to the Server `descriptor` describes, reached at `address`,
/// granting `grant`.
async fn invite_to(
    descriptor: &RuntimeDescriptor,
    address: std::net::SocketAddr,
    grant: PeerGrant,
) -> String {
    let invite: IssuedInvite = super::loopback_client()
        .post(format!("{}/v1/pairing/invites", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .json(&IssueInviteRequest::offering(vec![Way::Direct(address)]).granting(grant))
        .send()
        .await
        .expect("ask for an Invite")
        .error_for_status()
        .expect("an Invite is issued")
        .json()
        .await
        .expect("decode the Invite");
    invite.invite.0
}

/// A Server for `channel` paired with `server`, however that one was started
/// and whatever it hosts, as a Peer holding `grant` there, which it is had to
/// Serve for: it knows `server` as [`REMOTE`].
pub async fn peer_of(server: &RunningServer, channel: &str, grant: PeerGrant) -> HostedServer {
    open_serving_of(server.descriptor()).await;
    let address = server.serving_address().expect("the Server Serves");
    let peer = HostedServer::start(channel, ServerTimings::default()).await;
    peer.redeem(invite_to(server.descriptor(), address, grant).await, REMOTE)
        .await;
    peer
}

/// A Serving Server and one Peer paired with it, which knows it as
/// [`REMOTE`]: the Server a remote brokered Subagent lives on, and the one
/// whose Session spawned it.
pub struct PairedServers {
    pub serving: HostedServer,
    pub peer: HostedServer,
    /// The key fingerprint the Serving Server knows the Peer by.
    pub peer_fingerprint: String,
}

impl PairedServers {
    /// Two Servers for `channel`, each running by `timings` and hosting the
    /// Claude double: the Serving one, and its Peer.
    pub async fn start(channel: &str, timings: ServerTimings) -> Self {
        Self::start_hosting(
            channel,
            timings,
            (ProviderId::new("claude"), claude_models()),
        )
        .await
    }

    /// As [`Self::start`], the Serving Server hosting a double of the Provider
    /// `hosted` names, offering the Models it gives.
    pub async fn start_hosting(
        channel: &str,
        timings: ServerTimings,
        hosted: (ProviderId, Vec<ModelDescriptor>),
    ) -> Self {
        let mut serving =
            HostedServer::start_hosting(&format!("{channel}-serving"), timings.clone(), hosted)
                .await;
        serving.serve().await;
        let peer = HostedServer::start(&format!("{channel}-peer"), timings).await;
        let peer_fingerprint = paired_peer(&serving, &peer).await;
        Self {
            serving,
            peer,
            peer_fingerprint,
        }
    }

    /// Has the Serving Server's user hold the Peer `fingerprint`'s work there
    /// to `ceiling`.
    pub async fn hold_to(&self, fingerprint: &str, ceiling: PostureCeiling) {
        self.serving
            .ask(
                Method::PATCH,
                &format!("/v1/pairing/peers/{fingerprint}"),
                Some(&serde_json::to_value(UpdatePeerRequest::reaching(ceiling)).unwrap()),
            )
            .await
            .error_for_status()
            .expect("the Grant is edited");
    }

    /// [`Self::hold_to`], of the one Peer it started with.
    pub async fn hold(&self, ceiling: PostureCeiling) {
        self.hold_to(&self.peer_fingerprint, ceiling).await;
    }

    /// Another Server for `channel`, paired with the Serving one as a Peer
    /// of its own that knows it as [`REMOTE`], and the key fingerprint the
    /// Serving Server knows it by.
    pub async fn another_peer(
        &self,
        channel: &str,
        timings: ServerTimings,
    ) -> (HostedServer, String) {
        let peer = HostedServer::start(&format!("{channel}-other-peer"), timings).await;
        let fingerprint = paired_peer(&self.serving, &peer).await;
        (peer, fingerprint)
    }

    pub async fn shutdown(self) {
        self.peer.shutdown().await;
        self.serving.shutdown().await;
    }
}

/// Pairs `peer` with `serving`, knowing it as [`REMOTE`], and answers the
/// key fingerprint `serving` then knows `peer` by: the one Peer it lists that
/// it did not before.
async fn paired_peer(serving: &HostedServer, peer: &HostedServer) -> String {
    let before = serving.peers().await;
    peer.pair_with(serving, REMOTE).await;
    serving
        .peers()
        .await
        .into_iter()
        .find(|listed| {
            !before
                .iter()
                .any(|known| known.fingerprint == listed.fingerprint)
        })
        .expect("the Serving Server lists its new Peer")
        .fingerprint
}
