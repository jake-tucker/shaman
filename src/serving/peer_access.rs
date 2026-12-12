//! What a Peer may ask of this Server's Session API, and what its Grant must
//! allow for it to (ADR-0106).
//!
//! Every route a Peer may ask is named in [`PEER_ROUTES`] with what it takes,
//! and nothing else reaches it: a route added to the Server and not classed
//! here is refused a Peer, and fails the tests that hold this table to the
//! Server's route table and to the Pairing wire's schema.

use axum::http::Method;

use crate::{
    protocol::{PeerCapability, PeerGrant},
    route_table::Route,
};

/// What a Peer's Grant must allow for the Peer to ask a route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PeerAccess {
    /// Nothing: any enrolled Peer may, one that is paused among them.
    Enrolled,
    Requires(PeerCapability),
}

/// Every route of the Session API a Peer may ask, as the Server's route table
/// spells it, and what asking it takes.
pub(super) const PEER_ROUTES: [(&str, &str, PeerAccess); 95] = {
    use PeerAccess::{Enrolled, Requires};
    const READ: PeerAccess = Requires(PeerCapability::SessionsRead);
    const OPERATE: PeerAccess = Requires(PeerCapability::SessionsOperate);
    const FILES: PeerAccess = Requires(PeerCapability::FilesystemRead);
    const USAGE: PeerAccess = Requires(PeerCapability::UsageRead);
    const AGENTS: PeerAccess = Requires(PeerCapability::AgentsRemote);
    [
        ("GET", "/health", Enrolled),
        ("GET", "/v1/session-events", READ),
        ("GET", "/v1/models", READ),
        ("POST", "/v1/skills", READ),
        ("GET", "/v1/workspaces", READ),
        ("GET", "/v1/attachments/{attachment_id}", READ),
        ("HEAD", "/v1/attachments/{attachment_id}", READ),
        ("GET", "/v1/sessions", READ),
        ("GET", "/v1/sessions/{session_id}", READ),
        ("GET", "/v1/sessions/{session_id}/with-summary", READ),
        ("GET", "/v1/sessions/{session_id}/outline", READ),
        ("GET", "/v1/sessions/{session_id}/reading", READ),
        ("GET", "/v1/sessions/{session_id}/events", READ),
        ("GET", "/v1/sessions/{session_id}/subagent-tree", READ),
        ("GET", "/v1/sessions/{session_id}/title/proposal", READ),
        ("GET", "/v1/sessions/{session_id}/context", READ),
        (
            "GET",
            "/v1/sessions/{session_id}/activities/{activity_id}/diffs",
            READ,
        ),
        // What a Forge and its Issue Trackers hold, read with this Server's
        // own sign-in, and what of it its Sessions link (ADR-0109, ADR-0110).
        ("GET", "/v1/forge/status", READ),
        ("GET", "/v1/forge/media", READ),
        ("GET", "/v1/issues/scopes", READ),
        ("POST", "/v1/issues/list", READ),
        ("POST", "/v1/issues/resolve-url", READ),
        ("POST", "/v1/issues/detail", READ),
        ("POST", "/v1/issues/statuses", READ),
        ("POST", "/v1/issues/comments/list", READ),
        ("POST", "/v1/issues/candidates", READ),
        ("POST", "/v1/issues/templates", READ),
        ("POST", "/v1/issues/linked-sessions", READ),
        ("GET", "/v1/issues/saved-views", READ),
        ("POST", "/v1/pull-requests/read", READ),
        ("POST", "/v1/pull-requests/list", READ),
        ("POST", "/v1/pull-requests/ci-logs", READ),
        ("POST", "/v1/pull-requests/statuses", READ),
        ("POST", "/v1/pull-requests/linked-sessions", READ),
        ("POST", "/v1/git/working-tree-status", READ),
        ("POST", "/v1/git/branch-pr-status", READ),
        ("POST", "/v1/git/resolve-pr", READ),
        ("GET", "/v1/git/stacked-actions/{action_id}/events", READ),
        ("GET", "/v1/workspaces/directory", FILES),
        ("POST", "/v1/workspaces/resolve", FILES),
        ("POST", "/v1/usage-metrics", USAGE),
        ("POST", "/v1/usage-metrics/insights", USAGE),
        ("POST", "/v1/sessions", OPERATE),
        ("DELETE", "/v1/sessions/{session_id}", OPERATE),
        ("POST", "/v1/sessions/{session_id}/agent-selection", OPERATE),
        (
            "POST",
            "/v1/sessions/{session_id}/approval-posture",
            OPERATE,
        ),
        ("POST", "/v1/sessions/{session_id}/settlement", OPERATE),
        ("POST", "/v1/sessions/{session_id}/icon", OPERATE),
        ("POST", "/v1/sessions/{session_id}/title", OPERATE),
        ("POST", "/v1/sessions/{session_id}/move", OPERATE),
        ("POST", "/v1/sessions/{session_id}/prompts", OPERATE),
        ("POST", "/v1/sessions/{session_id}/compact", OPERATE),
        ("POST", "/v1/sessions/{session_id}/interrupt", OPERATE),
        ("POST", "/v1/sessions/{session_id}/viewed", OPERATE),
        ("POST", "/v1/sessions/{session_id}/title/proposal", OPERATE),
        (
            "POST",
            "/v1/sessions/{session_id}/prompts/{prompt_id}/promote",
            OPERATE,
        ),
        (
            "POST",
            "/v1/sessions/{session_id}/prompts/{prompt_id}/cancel",
            OPERATE,
        ),
        (
            "POST",
            "/v1/sessions/{session_id}/questionnaires/{id}",
            OPERATE,
        ),
        (
            "POST",
            "/v1/sessions/{session_id}/approvals/{id}/decision",
            OPERATE,
        ),
        ("POST", "/v1/attachments", OPERATE),
        ("POST", "/v1/workspaces/icon", OPERATE),
        ("POST", "/v1/workspaces/description", OPERATE),
        ("POST", "/v1/workspaces/sidekick", OPERATE),
        ("POST", "/v1/checkouts/prepare", OPERATE),
        ("POST", "/v1/checkouts/removal-preview", OPERATE),
        ("POST", "/v1/checkouts/remove", OPERATE),
        ("PUT", "/v1/landing-agent-selection", OPERATE),
        ("POST", "/v1/models/refresh", OPERATE),
        ("POST", "/v1/models/warm", OPERATE),
        ("POST", "/v1/skills/refresh", OPERATE),
        // What changes a Forge as this Server's user, what a Session links
        // and watches, the Saved Views kept here, and the Worktrees a pull
        // request is checked out into and committed, pushed and opened from.
        ("POST", "/v1/issues/create", OPERATE),
        ("POST", "/v1/issues/update", OPERATE),
        ("POST", "/v1/issues/state", OPERATE),
        ("POST", "/v1/issues/comments", OPERATE),
        ("POST", "/v1/issues/reactions", OPERATE),
        ("POST", "/v1/issues/saved-views", OPERATE),
        ("PUT", "/v1/issues/saved-views/{view_id}", OPERATE),
        ("DELETE", "/v1/issues/saved-views/{view_id}", OPERATE),
        ("POST", "/v1/sessions/{session_id}/issues", OPERATE),
        ("DELETE", "/v1/sessions/{session_id}/issues", OPERATE),
        ("POST", "/v1/sessions/{session_id}/pull-requests", OPERATE),
        ("DELETE", "/v1/sessions/{session_id}/pull-requests", OPERATE),
        (
            "PUT",
            "/v1/sessions/{session_id}/pull-requests/watch",
            OPERATE,
        ),
        (
            "DELETE",
            "/v1/sessions/{session_id}/pull-requests/watch",
            OPERATE,
        ),
        ("POST", "/v1/git/checkout-pr", OPERATE),
        ("POST", "/v1/git/generate-commit-message", OPERATE),
        ("POST", "/v1/git/generate-pr-draft", OPERATE),
        ("POST", "/v1/git/stacked-actions", OPERATE),
        (
            "POST",
            "/v1/git/stacked-actions/{action_id}/cancel",
            OPERATE,
        ),
        ("POST", "/v1/workspaces/clone", AGENTS),
        ("POST", "/v1/brokered-subagents", AGENTS),
        ("GET", "/v1/sessions/{session_id}/brokered-reading", AGENTS),
        ("POST", "/v1/sessions/{session_id}/delegations", AGENTS),
        (
            "PUT",
            "/v1/sessions/{session_id}/remote-parent-posture",
            AGENTS,
        ),
        ("GET", "/v1/sessions/{session_id}/brokered-events", AGENTS),
    ]
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PeerRouteClass {
    /// A route of the Session API a Peer may ask, where its Grant allows it.
    Api(PeerAccess),
    /// This Server's own administration, refused every Peer.
    Administration,
    /// Served on the loopback listener alone, and to a Peer not at all: the
    /// Broker, whose tokens name this machine's own Provider Sessions.
    LoopbackOnly,
    /// No route a Peer is served: it reads as one this Server lacks, as a
    /// route an older Server lacks does.
    Unserved,
}

/// How a Peer's asking `method` of `path`, spelled as the router is asked it,
/// is judged.
pub(super) fn peer_route_class(method: &Method, path: &str) -> PeerRouteClass {
    // Administration is told by what a path means, however it is spelled, and
    // before anything is looked up by its spelling.
    let Some(meant) = route_as_meant(path) else {
        return PeerRouteClass::Administration;
    };
    if crate::broker::is_broker_path(&meant) {
        return PeerRouteClass::LoopbackOnly;
    }
    if is_administration(method, &meant) {
        return PeerRouteClass::Administration;
    }
    PEER_ROUTES
        .iter()
        .find(|(answers, at, _)| {
            Route {
                method: answers,
                path: at,
            }
            .answers(method, path)
        })
        .map_or(PeerRouteClass::Unserved, |(_, _, access)| {
            PeerRouteClass::Api(*access)
        })
}

/// Whether `method` of `path`, spelled as it is meant, administers this
/// Server, which no Peer does.
fn is_administration(method: &Method, path: &str) -> bool {
    let beneath = |root: &str| {
        path.strip_prefix(root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let settings_mutation = *method == Method::POST && path == "/v1/settings";
    let stop = *method == Method::POST && path == "/v1/server/stop";
    settings_mutation
        || stop
        || beneath("/v1/pairing")
        // A Pairing reaches this Server's own work and never its Remotes,
        // which paired with it and not with the Peer (ADR-0105).
        || beneath("/v1/remotes")
        || beneath("/v1/relays")
        // Which key a Server proves itself by is for its own machine alone to
        // say (ADR-0096).
        || beneath("/v1/server/identity")
        // Which Providers a Server hosts, and how each is launched, is set up
        // on that Server alone (ADR-0091): a Peer uses what it hosts.
        || beneath("/v1/providers")
        // The Server's own event stream tells its Clients of its Settings and
        // its Relays, which are its administration.
        || path == "/v1/events"
        // Only a Client's own Server is onboarded; a Remote's is its own
        // affair.
        || path == "/v1/onboarded"
        // An update replaces this machine's Shaman alone: a Remote is never
        // updated over a Pairing (ADR-0099).
        || beneath("/v1/update")
        // Only a Client's own Server says where a Client with no directory of
        // its own opens; the Outlook is never turned toward a Remote then.
        || path == "/v1/workspaces/recent"
        // WSL2 discovery, bootstrap, and lifecycle are this Windows Server's
        // own administration: a Peer never drives them over a Pairing.
        || beneath("/v1/wsl")
        // A Forge Host's configuration, its saved token, and how it is
        // authenticated are this Server's own: a Peer reads only how each host
        // stands, redacted, and the images it serves (ADR-0109).
        || (beneath("/v1/forge")
            && path != crate::protocol::FORGE_STATUS_PATH
            && path != crate::protocol::FORGE_MEDIA_PATH)
}

/// The Capability a Peer holding `grant` lacks for what it asks, where it
/// lacks one: `access` is what the route takes, and `as_sidekick` says whether
/// the act is asked in the name of a Sidekick on the Peer, which takes
/// [`PeerCapability::AgentsRemote`] beside it.
///
/// The second is a Peer's own word: one that says nothing of its Sidekick is
/// asked no more than a user is, so it contains a fleet's own Sidekicks and
/// no Peer that lies (ADR-0077).
pub(super) fn lacking(
    grant: &PeerGrant,
    access: PeerAccess,
    as_sidekick: bool,
) -> Option<PeerCapability> {
    let for_route = match access {
        PeerAccess::Enrolled => None,
        PeerAccess::Requires(capability) => Some(capability),
    };
    for_route
        .into_iter()
        .chain(as_sidekick.then_some(PeerCapability::AgentsRemote))
        .find(|capability| !grant.allows(*capability))
}

/// Whether the Session API's route `method` `path` is an act a Sidekick may
/// perform on the user's behalf, whose operation judges its author: admitting
/// a Prompt, interrupting, settling or unsettling, Moving, answering a
/// Questionnaire, setting a Workspace's Description, or Cloning a Repository
/// URL into a Workspace Root.
pub(super) fn takes_an_author(method: &Method, path: &str) -> bool {
    if *method != Method::POST {
        return false;
    }
    let segments = path.trim_matches('/').split('/').collect::<Vec<_>>();
    matches!(
        segments.as_slice(),
        ["v1", "workspaces", "description" | "clone"]
            | [
                "v1",
                "sessions",
                _,
                "prompts" | "interrupt" | "settlement" | "move"
            ]
            | ["v1", "sessions", _, "questionnaires", _]
    )
}

/// How many times a path is percent decoded to see what it means.
pub(super) const MOST_ROUTE_DECODES: usize = 3;

/// `path` as a router might be taken to mean it, however it is spelled: percent
/// decoded until it no longer changes, in lower case, with empty and dot segments
/// resolved. The guard judges this rather than the spelling, so what it refuses
/// does not rest on the router declining to read `%70airing`, `/V1/` or `//`; a
/// Session API route it lets through is still asked for as it was spelled. None
/// where it is still encoded past [`MOST_ROUTE_DECODES`]: decoding on would cost
/// a pass of the whole path for each layer, which no route needs.
fn route_as_meant(path: &str) -> Option<String> {
    let mut decoded = path.to_owned();
    for _ in 0..MOST_ROUTE_DECODES {
        decoded = percent_decoded(&decoded);
    }
    if percent_decoded(&decoded) != decoded {
        return None;
    }
    let lowered = decoded.to_lowercase();
    let mut segments = Vec::new();
    for segment in lowered.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    Some(format!("/{}", segments.join("/")))
}

/// `text` with each `%XX` read as the byte it says, as text.
fn percent_decoded(text: &str) -> String {
    String::from_utf8_lossy(&crate::paths::percent_decoded(text)).into_owned()
}
