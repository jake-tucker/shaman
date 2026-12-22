//! Reading at an Origin: the Sessions and Workspaces this Server holds, and
//! a paired Remote's, read through one interface.
//!
//! A Sidekick never speaks to a Remote itself (ADR 0044). What it reads of
//! one, its own Server fetches through the Pairing as a Client turned toward
//! that Remote fetches what it reads — the Remote's own Session API, asked
//! through [`Redeemer::ask_remote`], the route behind the local
//! Server's `/v1/remotes/{name}` — and answers here in the very types this
//! Server's own reads answer in. So a Broker Tool reads every Origin alike.
//! A Session is read as an excerpt the Server holding it takes, so a
//! Remote's own Session API windows a Remote's Session and only the slice
//! asked for crosses the Pairing (ADR 0049). What a Sidekick does to a
//! Remote is carried the same way, by the operations in [`super::acts_at`],
//! through [`RemoteReach::act`].
//!
//! Nothing read from a Remote is kept. Each read asks the Remote afresh and
//! is answered only by what the Remote says to it then, so a Remote that does
//! not answer — one that cannot be reached, says nothing within the reach
//! timeout, refuses this Server's key, or speaks another protocol — is named
//! as not answering, saying why, and is never answered for from what it last
//! said. A listing ranging Everywhere asks this Server and every paired
//! Remote at once, and answers with what answered and the Remotes that did
//! not. What a Remote said stands only while its Pairing does: one unpaired,
//! or paired anew under its name, before a read answers takes what it said
//! with it.
//!
//! A Remote is read no further than the reach budget: an answer running past
//! it — faulty, or worse — is not taken into memory whole, and the Remote is
//! named as having said too much.

use std::{collections::HashMap, fmt, time::Duration};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header::CONTENT_TYPE},
};
use futures_util::{StreamExt, future::join_all};
use serde::{Serialize, de::DeserializeOwned};
use shaman_client::sse::Eventsource;
use tokio::sync::watch;

use super::SessionOperations;
use crate::{
    pairing::{PairingFailure, Redeemer},
    protocol::{
        ACT_HEADER, ActId, Author, FOR_AGENT_HEADER, Health, ModelCatalog, Outlook, PeerCapability,
        PeerRefusal, ReadRequest, Remote, RemoteHostInfo, RemoteStatus, SessionError,
        SessionErrorCode, SessionId, SessionListItem, SessionListing, SessionReadingAnswer,
        SessionReadingQuery, SnapshotWithSummary, Workspace, WorkspaceId, WorkspaceListing,
        WorkspacePaths, WorkspaceUnavailability,
    },
    session_projection::agent_reading::{self, KnownRemote, ReadAt},
    sessions::Pairing,
    wsl::{WakeDemand, WslSupervisor},
};

/// Where a Server's Session API lists its top-level Sessions.
pub(super) const SESSIONS_PATH: &str = "/v1/sessions";

/// Where a Server's Session API lists the Workspaces it knows.
pub(super) const WORKSPACES_PATH: &str = "/v1/workspaces";

/// Where a Server's Session API lists the Providers and Models it hosts.
const MODELS_PATH: &str = "/v1/models";

/// Where a Server answers how it stands, the paths it spells its Workspaces
/// in among it.
const HEALTH_PATH: &str = "/health";

/// A Remote as it was paired when it was asked after, and the generation of
/// the Pairing it was paired by (see [`Pairing`]).
#[derive(Clone, Debug)]
pub(crate) struct Paired {
    pub(crate) remote: Remote,
    pub(crate) generation: u64,
}

impl Paired {
    /// The Pairing it was paired by.
    pub(crate) fn pairing(&self) -> Pairing {
        Pairing {
            fingerprint: self.remote.fingerprint.clone(),
            generation: self.generation,
        }
    }
}

/// How this Server reaches its Remotes for a read: through the Pairing, as a
/// Client's request turned toward one is carried, giving each Remote
/// `timeout` to answer and reading no more than `budget` bytes of it.
#[derive(Clone)]
pub(crate) struct RemoteReach {
    redeemer: Redeemer,
    wsl: Option<WslSupervisor>,
    timeout: Duration,
    budget: usize,
    /// How long a Remote is given to answer an act that makes a new Managed
    /// Worktree there.
    worktree_timeout: Duration,
}

impl RemoteReach {
    pub(crate) fn new(
        redeemer: Redeemer,
        timeout: Duration,
        budget: usize,
        worktree_timeout: Duration,
    ) -> Self {
        Self {
            redeemer,
            wsl: None,
            timeout,
            budget,
            worktree_timeout,
        }
    }

    /// Attaches the Server's Windows WSL2 supervisor so Remote reads enforce
    /// the per-distro lazy wake gate (distinguishing `Everywhere` passive
    /// reads from explicit `origin` targeted calls, ADR-0104).
    pub(crate) fn with_wsl_supervisor(mut self, wsl: WslSupervisor) -> Self {
        self.wsl = Some(wsl);
        self
    }

    async fn ensure_wsl_ready(&self, name: &str, demand: WakeDemand) -> Result<(), OriginRefusal> {
        let Some(wsl) = &self.wsl else {
            return Ok(());
        };
        let silent = |silence| OriginRefusal::Silent(SilentRemote::new(name, silence));
        match tokio::time::timeout(self.timeout, wsl.ensure_remote_ready(name, demand)).await {
            Err(_) => Err(silent(Silence::TimedOut(self.timeout))),
            Ok(Ok(())) => Ok(()),
            Ok(Err(failure)) => Err(if failure.key_mismatch {
                silent(Silence::UnreachableReason(
                    failure.message.trim_end_matches('.').to_owned(),
                ))
            } else {
                match failure.code {
                    SessionErrorCode::RemoteNotFound => {
                        OriginRefusal::UnknownRemote(name.to_owned())
                    }
                    SessionErrorCode::PairingAuthenticationFailed => silent(Silence::Revoked),
                    SessionErrorCode::PairingServerBehind => silent(Silence::Behind),
                    SessionErrorCode::PairingPeerBehind => silent(Silence::Ahead),
                    _ if failure.unreachable.is_some() => silent(Silence::UnreachableReason(
                        failure.message.trim_end_matches('.').to_owned(),
                    )),
                    _ => silent(Silence::Unreachable),
                }
            }),
        }
    }

    /// This reach, giving each Remote as long to answer as making a new
    /// Managed Worktree may take there: the Remote waits on the Errand naming
    /// the Worktree before it makes it, which alone may take most of what any
    /// other act is given.
    pub(super) fn making_a_worktree(&self) -> Self {
        self.answering_within(self.worktree_timeout)
    }

    /// This reach, giving each Remote as long to answer as a Forge it asks
    /// in turn may take it, which is as long as any other work of its own.
    pub(super) fn while_a_forge_answers(&self) -> Self {
        self.answering_within(self.worktree_timeout)
    }

    /// Every Remote this Server is paired with, in the order paired, with
    /// the Pairing each is paired by.
    pub(super) fn all_paired(&self) -> Vec<Paired> {
        self.redeemer
            .remote_pairings()
            .into_iter()
            .map(|(remote, generation)| Paired { remote, generation })
            .collect()
    }

    /// This reach, giving each Remote `timeout` to answer instead: for an
    /// act that takes as long as the work it asks for does.
    pub(super) fn answering_within(&self, timeout: Duration) -> Self {
        Self {
            timeout,
            ..self.clone()
        }
    }

    /// The Remotes this Server is paired with, in the order paired.
    fn paired(&self) -> Vec<Remote> {
        self.redeemer.committed_remotes()
    }

    /// The Remote paired as `name`.
    pub(super) fn named(&self, name: &str) -> Result<Remote, OriginRefusal> {
        self.paired()
            .into_iter()
            .find(|remote| remote.name == name)
            .ok_or_else(|| OriginRefusal::UnknownRemote(name.to_owned()))
    }

    /// The name each Remote paired now is paired as, by the key fingerprint
    /// it is paired with.
    pub(super) fn paired_by_fingerprint(&self) -> HashMap<String, String> {
        self.paired()
            .into_iter()
            .map(|remote| (remote.fingerprint, remote.name))
            .collect()
    }

    /// The Remote paired as `name`, with the Pairing it is paired by.
    pub(super) fn pairing(&self, name: &str) -> Result<Paired, OriginRefusal> {
        self.redeemer
            .remote_pairings()
            .into_iter()
            .find(|(remote, _)| remote.name == name)
            .map(|(remote, generation)| Paired { remote, generation })
            .ok_or_else(|| OriginRefusal::UnknownRemote(name.to_owned()))
    }

    /// The generation of the last Pairing made: a Remote that is not paired
    /// now by a name that was paired before this answered has had every
    /// Pairing by it up to this one end.
    pub(super) fn pairings_made(&self) -> u64 {
        self.redeemer.pairings_made()
    }

    /// Whether `asked` is paired still by the very Pairing it was when it
    /// was asked — not one made anew by its name since, even to the same
    /// key — so what is owed through it is still owed.
    pub(super) fn still_paired_by(&self, asked: &Paired) -> Result<(), OriginRefusal> {
        match self.pairing(&asked.remote.name) {
            Ok(paired) if paired.generation == asked.generation => Ok(()),
            Ok(_) => Err(OriginRefusal::Silent(SilentRemote::new(
                &asked.remote.name,
                Silence::Repaired,
            ))),
            Err(refusal) => Err(refusal),
        }
    }

    /// Whether the exact Pairing `asked` was followed under still stands under
    /// another name (the Remote was renamed rather than unpaired).
    pub(super) fn renamed_from(&self, asked: &Paired) -> bool {
        self.redeemer
            .remote_pairings()
            .into_iter()
            .any(|(remote, generation)| {
                remote.name != asked.remote.name
                    && remote.fingerprint == asked.remote.fingerprint
                    && generation == asked.generation
            })
    }

    /// Whether `asked` is paired still as it was when it was asked — by the
    /// same name, with the same key — so what it said is still this Server's
    /// to give.
    pub(super) fn still_paired(&self, asked: &Remote) -> Result<(), OriginRefusal> {
        match self
            .paired()
            .into_iter()
            .find(|remote| remote.name == asked.name)
        {
            None => Err(OriginRefusal::UnknownRemote(asked.name.clone())),
            Some(remote) if remote.fingerprint == asked.fingerprint => Ok(()),
            Some(_) => Err(OriginRefusal::Silent(SilentRemote::new(
                &asked.name,
                Silence::Repaired,
            ))),
        }
    }

    /// Whether the Remote `name` answers now, asked as a Client's probe of it
    /// asks, along with the host metadata it reported where it did.
    pub(super) async fn answers(
        &self,
        name: &str,
    ) -> Result<Option<RemoteHostInfo>, OriginRefusal> {
        self.ensure_wsl_ready(name, WakeDemand::Passive).await?;
        let silence =
            match tokio::time::timeout(self.timeout, self.redeemer.probe_remote(name)).await {
                Err(_) => Silence::TimedOut(self.timeout),
                Ok(Err(failure)) if failure.code == SessionErrorCode::RemoteNotFound => {
                    return Err(OriginRefusal::UnknownRemote(name.to_owned()));
                }
                Ok(Err(failure)) => Silence::Failed(failure.message),
                Ok(Ok(health)) => match health.status {
                    RemoteStatus::Available => return Ok(health.host),
                    RemoteStatus::Unavailable => Silence::Unreachable,
                    RemoteStatus::Revoked => Silence::Revoked,
                    RemoteStatus::Behind => Silence::Behind,
                    RemoteStatus::Ahead => Silence::Ahead,
                },
            };
        Err(OriginRefusal::Silent(SilentRemote::new(name, silence)))
    }

    /// What the Remote `name`'s Session API answers `request` with, carried
    /// through the Pairing as the act of `author` where it names one, and read
    /// whole within the reach timeout and budget. A Remote that could not be
    /// asked, or did not answer whole, is refused for it.
    async fn exchange(
        &self,
        name: &str,
        request: Request<Body>,
        author: Option<&Author>,
    ) -> Result<Exchanged, OriginRefusal> {
        self.exchange_with_demand(name, request, author, WakeDemand::Targeted)
            .await
    }

    async fn exchange_with_demand(
        &self,
        name: &str,
        mut request: Request<Body>,
        author: Option<&Author>,
        demand: WakeDemand,
    ) -> Result<Exchanged, OriginRefusal> {
        // Everything asked through here is asked for an Agent of this
        // Server's, and none of it by a person waiting at a Client.
        request
            .headers_mut()
            .insert(FOR_AGENT_HEADER, HeaderValue::from_static("1"));
        self.ensure_wsl_ready(name, demand).await?;
        let exchange = async {
            let response =
                crate::serving::proxy_remote(&self.redeemer, name, request, author).await?;
            let status = response.status();
            let headers = response.headers().clone();
            Ok::<_, PairingFailure>((
                status,
                headers,
                read_within(response.into_body(), self.budget).await,
            ))
        };
        let silent = |silence| OriginRefusal::Silent(SilentRemote::new(name, silence));
        match tokio::time::timeout(self.timeout, exchange).await {
            Err(_) => Err(silent(Silence::TimedOut(self.timeout))),
            Ok(Err(failure)) => Err(match failure.code {
                SessionErrorCode::RemoteNotFound => OriginRefusal::UnknownRemote(name.to_owned()),
                SessionErrorCode::PairingAuthenticationFailed => silent(Silence::Revoked),
                SessionErrorCode::PairingServerBehind => silent(Silence::Behind),
                SessionErrorCode::PairingPeerBehind => silent(Silence::Ahead),
                SessionErrorCode::PairingOutcomeUnknown => silent(Silence::BrokeOff),
                _ => silent(Silence::Unreachable),
            }),
            // The Remote stopped answering partway through what it said.
            Ok(Ok((_, _, Err(Unread::Broken)))) => Err(silent(Silence::BrokeOff)),
            Ok(Ok((_, _, Err(Unread::PastBudget)))) => {
                Err(silent(Silence::PastBudget(self.budget)))
            }
            Ok(Ok((status, headers, Ok(body)))) => {
                let error = (!status.is_success())
                    .then(|| serde_json::from_slice::<SessionError>(&body).ok())
                    .flatten();
                // The Pairing's own refusals say the Remote was never asked.
                match error.as_ref().map(|error| error.code) {
                    Some(SessionErrorCode::PairingServerBehind) => {
                        return Err(silent(Silence::Behind));
                    }
                    Some(SessionErrorCode::PairingPeerBehind) => {
                        return Err(silent(Silence::Ahead));
                    }
                    Some(SessionErrorCode::PairingAuthenticationFailed) => {
                        return Err(silent(Silence::Revoked));
                    }
                    // The Remote could not reach its own Session API for the
                    // request.
                    Some(SessionErrorCode::PairingConnectionFailed) => {
                        return Err(silent(Silence::Unreachable));
                    }
                    // Its own Session API took the request, and its answer
                    // was lost.
                    Some(SessionErrorCode::PairingOutcomeUnknown) => {
                        return Err(silent(Silence::BrokeOff));
                    }
                    // A not-found saying nothing is a route it does not have:
                    // it is older than what was asked.
                    None if status == StatusCode::NOT_FOUND => {
                        return Err(silent(Silence::TooOld));
                    }
                    _ => {}
                }
                Ok(Exchanged {
                    remote: name.to_owned(),
                    status,
                    headers,
                    body,
                    error,
                })
            }
        }
    }

    /// What the Remote `name`'s Session API answers a `GET` of
    /// `path_and_query` with, asked through the Pairing and decoded as `T`.
    pub(super) async fn get<T: DeserializeOwned>(
        &self,
        name: &str,
        path_and_query: &str,
    ) -> Result<T, RemoteReadFailure> {
        self.get_with_demand(name, path_and_query, WakeDemand::Targeted)
            .await
    }

    /// Passive `GET` used by broad `Everywhere` listings so stopped WSL2
    /// distros are never rebooted in the background (ADR-0104).
    pub(super) async fn get_passive<T: DeserializeOwned>(
        &self,
        name: &str,
        path_and_query: &str,
    ) -> Result<T, RemoteReadFailure> {
        self.get_with_demand(name, path_and_query, WakeDemand::Passive)
            .await
    }

    async fn get_with_demand<T: DeserializeOwned>(
        &self,
        name: &str,
        path_and_query: &str,
        demand: WakeDemand,
    ) -> Result<T, RemoteReadFailure> {
        let request = Request::get(path_and_query)
            .body(Body::empty())
            .expect("a Session API path makes a request");
        let exchanged = self
            .exchange_with_demand(name, request, None, demand)
            .await?;
        let silent = |silence| RemoteReadFailure::from(SilentRemote::new(name, silence));
        if exchanged.status.is_success() {
            return serde_json::from_slice(&exchanged.body)
                .map_err(|_| silent(unreadable_answer()));
        }
        if let Some(refusal) = exchanged
            .error
            .as_ref()
            .and_then(SessionError::peer_refusal)
        {
            return Err(silent(Silence::Forbidden(refusal)));
        }
        Err(match exchanged.error.map(|error| error.code) {
            Some(SessionErrorCode::SessionNotFound) => RemoteReadFailure::SessionNotFound,
            Some(SessionErrorCode::SessionUnreadable) => RemoteReadFailure::SessionUnreadable,
            // What it would have answered runs past the budget, which it
            // was told, so it said so rather than answer.
            Some(SessionErrorCode::ReadingTooLarge) => silent(Silence::PastBudget(self.budget)),
            _ => silent(Silence::Failed(failed_with(exchanged.status))),
        })
    }

    /// What the Remote `name`'s Session API answers the act `method` of
    /// `path` asks for, `body` sent with it as JSON where there is one: the
    /// act `author` performs, carried through the Pairing as a Client's act
    /// is and named there as a Sidekick's on this Peer — the act `act`, by
    /// which what it leaves there is told for its own. A Remote that could
    /// not be asked, did not answer, or refused the act is refused for it,
    /// and nothing is kept to ask it again.
    pub(super) async fn act(
        &self,
        name: &str,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
        author: &Author,
        act: ActId,
    ) -> Result<Exchanged, RemoteActRefusal> {
        let remote = self.named(name)?;
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(ACT_HEADER, act.to_string());
        let request = match body {
            Some(body) => request
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(body).expect("an act's terms always serialize"),
                )),
            None => request.body(Body::empty()),
        }
        .expect("a Session API path makes a request");
        let exchanged = match self.exchange(name, request, Some(author)).await {
            // The Remote answered: what it said of the act stands, however
            // the Pairing changed meanwhile.
            Ok(exchanged) => exchanged,
            // Once the act may have reached it, nothing learned afterwards —
            // the Pairing ended or replaced — says it was not done.
            Err(refusal) if refusal.may_have_acted() => {
                return Err(RemoteActRefusal::Origin(refusal));
            }
            // It never reached the Remote; a Pairing that no longer stands
            // as it did is the truer reason why.
            Err(refusal) => {
                self.still_paired(&remote)?;
                return Err(RemoteActRefusal::Origin(refusal));
            }
        };
        if exchanged.status.is_success() {
            return Ok(exchanged);
        }
        Err(exchanged.refusal())
    }

    /// What the Remote `name`'s Session API answers `method` of `path` with,
    /// `body` sent with it as JSON where there is one: a request this Server
    /// makes of its own, as the Peer it is there, on no Agent's behalf — as
    /// it drives the brokered Subagents it spawned there (ADR-0095). A
    /// Remote that could not be asked, did not answer, or refused is refused
    /// for it, saying whether what was asked may have reached it.
    pub(super) async fn ask_as_peer(
        &self,
        name: &str,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
    ) -> Result<Exchanged, RemoteActRefusal> {
        let request = Request::builder().method(method).uri(path);
        let request = match body {
            Some(body) => request
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(body).expect("a request's terms always serialize"),
                )),
            None => request.body(Body::empty()),
        }
        .expect("a Session API path makes a request");
        let exchanged = self.exchange(name, request, None).await?;
        if exchanged.status.is_success() {
            return Ok(exchanged);
        }
        Err(exchanged.refusal())
    }

    /// What the Remote `name`'s Session API answers a `POST` of `body` to
    /// `path` with, decoded as `T`: a request that changes nothing there,
    /// asked through the Pairing as a Client's is and on no one's behalf, on
    /// the way to an act. A Remote that refuses it refuses in its own words;
    /// one that could not be asked, or did not answer, is refused so.
    pub(super) async fn post_for_act<T: DeserializeOwned>(
        &self,
        name: &str,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, RemoteActRefusal> {
        let remote = self.named(name)?;
        let request = Request::post(path)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(body).expect("a request's terms always serialize"),
            ))
            .expect("a Session API path makes a request");
        let exchanged = self.exchange(name, request, None).await;
        self.still_paired(&remote)?;
        let exchanged = exchanged?;
        if exchanged.status.is_success() {
            return exchanged.read();
        }
        Err(exchanged.refusal())
    }

    /// What the Remote `name` answers a `POST` of `body` to `path` with, as
    /// one of many a listing ranging Everywhere asks: a stopped WSL2 distro
    /// is not started to be asked, and one that answers with anything but
    /// what was asked is silent, saying why.
    pub(super) async fn post_passive<T: DeserializeOwned>(
        &self,
        name: &str,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, OriginRefusal> {
        let remote = self.named(name)?;
        let request = Request::post(path)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(body).expect("a request's terms always serialize"),
            ))
            .expect("a Session API path makes a request");
        let exchanged = self
            .exchange_with_demand(name, request, None, WakeDemand::Passive)
            .await;
        self.still_paired(&remote)?;
        let exchanged = exchanged?;
        let silent = |silence| OriginRefusal::Silent(SilentRemote::new(name, silence));
        if !exchanged.status.is_success() {
            return Err(silent(Silence::Failed(failed_with(exchanged.status))));
        }
        serde_json::from_slice(&exchanged.body).map_err(|_| silent(unreadable_answer()))
    }

    /// The events the Remote `name`'s Session API streams at `path`, opened
    /// through the Pairing as a Client's subscription to that Remote is. The
    /// whole of the opening — the Remote's answer, and the refusal it gives
    /// where it gives one — is given the reach timeout; after it, the
    /// events are read as they come for as long as the Remote goes on,
    /// each no longer than the reach budget, and the stream ends with an
    /// error once the Remote says nothing at all — not even the keep-alive
    /// its streams send — for `silence_limit`.
    pub(super) async fn events(
        &self,
        name: &str,
        path: &str,
        silence_limit: Duration,
    ) -> Result<RemoteEvents, OriginRefusal> {
        self.ensure_wsl_ready(name, WakeDemand::Passive).await?;
        let request = Request::get(path)
            .body(Body::empty())
            .expect("a Session API path makes a request");
        let silent = |silence| OriginRefusal::Silent(SilentRemote::new(name, silence));
        let opening = async {
            let response =
                crate::serving::proxy_remote(&self.redeemer, name, request, None).await?;
            if response.status().is_success() {
                return Ok(Ok(response));
            }
            Ok::<_, PairingFailure>(Err(read_within(response.into_body(), self.budget)
                .await
                .unwrap_or_default()))
        };
        match tokio::time::timeout(self.timeout, opening).await {
            Err(_) => Err(silent(Silence::TimedOut(self.timeout))),
            Ok(Err(failure)) => Err(match failure.code {
                SessionErrorCode::RemoteNotFound => OriginRefusal::UnknownRemote(name.to_owned()),
                SessionErrorCode::PairingAuthenticationFailed => silent(Silence::Revoked),
                SessionErrorCode::PairingServerBehind => silent(Silence::Behind),
                SessionErrorCode::PairingPeerBehind => silent(Silence::Ahead),
                _ => silent(Silence::Unreachable),
            }),
            Ok(Ok(Err(refused))) => {
                let refused = serde_json::from_slice::<SessionError>(&refused).ok();
                if let Some(refusal) = refused.as_ref().and_then(SessionError::peer_refusal) {
                    return Err(silent(Silence::Forbidden(refusal)));
                }
                Err(match refused.map(|error| error.code) {
                    Some(SessionErrorCode::PairingServerBehind) => silent(Silence::Behind),
                    Some(SessionErrorCode::PairingPeerBehind) => silent(Silence::Ahead),
                    Some(SessionErrorCode::PairingAuthenticationFailed) => silent(Silence::Revoked),
                    Some(SessionErrorCode::SessionNotFound) => silent(Silence::NotHeld),
                    _ => silent(Silence::Unreachable),
                })
            }
            Ok(Ok(Ok(response))) => Ok(Box::pin(
                within_event_budget(
                    within_silence_limit(response.into_body().into_data_stream(), silence_limit),
                    self.budget,
                )
                .eventsource(),
            )),
        }
    }

    /// Waits until the Remote `name`, having refused what takes `wanted`, is
    /// worth asking again, as [`Redeemer::allowed_again`] says.
    pub(super) async fn allowed_again(&self, name: &str, wanted: Option<PeerCapability>) {
        self.redeemer.allowed_again(name, wanted).await;
    }

    /// Whether the Remote `name`, as it last said, lets this Server do what
    /// `capability` allows; one not paired lets it do nothing it could refuse.
    pub(super) fn lets(&self, name: &str, capability: PeerCapability) -> bool {
        self.named(name)
            .is_ok_and(|remote| remote.allows(capability))
    }

    /// This Server's own key fingerprint, which every Remote it is paired
    /// with knows it by as a Peer; `None` where its identity cannot be read.
    pub(super) fn own_fingerprint(&self) -> Option<String> {
        self.redeemer.own_fingerprint().ok()
    }

    /// How long a Remote is given to answer.
    pub(super) fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The most this Server reads of one answer from a Remote.
    pub(super) fn budget(&self) -> usize {
        self.budget
    }

    /// What moves on with every change to the Remotes this Server is paired
    /// with.
    pub(super) fn pairing_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.redeemer.pairing_changes()
    }

    /// The top-level Sessions the Remote `name` holds, as its own listing
    /// gives them now.
    pub(super) async fn sessions_of(
        &self,
        name: &str,
    ) -> Result<Vec<SessionListItem>, OriginRefusal> {
        let remote = self.named(name)?;
        let read = self.get::<SessionListing>(name, SESSIONS_PATH).await;
        self.still_paired(&remote)?;
        read.map(|listing| listing.0)
            .map_err(|failure| failure.of_listing(name))
    }

    /// What the Remote `name` answers a `GET` of `path` with, decoded as
    /// `T`, read on the way to an act: refused as the act would be.
    pub(super) async fn read_for_act<T: DeserializeOwned>(
        &self,
        name: &str,
        path: &str,
    ) -> Result<T, RemoteActRefusal> {
        let remote = self.named(name)?;
        let read = self.get(name, path).await;
        self.still_paired(&remote)?;
        read.map_err(|failure| failure.of_listing(name).into())
    }
}

/// A Remote's whole answer to one request: its status, its headers, its body,
/// and the Session error the body says where the status is one.
pub(super) struct Exchanged {
    remote: String,
    status: StatusCode,
    pub(super) headers: HeaderMap,
    body: Vec<u8>,
    error: Option<SessionError>,
}

impl Exchanged {
    /// Whether the Remote answered with nothing more to say than that it was
    /// done.
    pub(super) fn is_empty(&self) -> bool {
        self.status == StatusCode::NO_CONTENT || self.body.is_empty()
    }

    /// The refusal a Remote that did not do what it was asked gave: in its
    /// own words, by the code it gave where it gave one.
    fn refusal(self) -> RemoteActRefusal {
        RemoteActRefusal::Refused {
            remote: self.remote,
            code: self.error.as_ref().map(|error| error.code),
            reason: match self.error {
                Some(error) => Refusal::Said(error.message),
                None => Refusal::Failed(failed_with(self.status)),
            },
        }
    }

    /// The body, read as `T`: the act was done, so one this Server cannot
    /// read is refused as a Remote that may have done it.
    pub(super) fn read<T: DeserializeOwned>(&self) -> Result<T, RemoteActRefusal> {
        serde_json::from_slice(&self.body).map_err(|_| {
            OriginRefusal::Silent(SilentRemote::new(&self.remote, unreadable_answer())).into()
        })
    }
}

/// What a Remote that answered with what this Server cannot read is said to
/// have done.
fn unreadable_answer() -> Silence {
    Silence::Failed("it answered with what this server could not read".to_owned())
}

/// The events a Remote streams, as they come.
pub(super) type RemoteEvents = std::pin::Pin<
    Box<
        dyn futures_util::Stream<
                Item = Result<
                    shaman_client::sse::Event,
                    shaman_client::sse::EventStreamError<std::io::Error>,
                >,
            > + Send,
    >,
>;

/// `body`, ended with an error once nothing at all arrives of it for
/// `silence_limit`.
fn within_silence_limit(
    body: impl futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send + 'static,
    silence_limit: Duration,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(Some(Box::pin(body)), move |body| async move {
        let mut body = body?;
        match tokio::time::timeout(silence_limit, body.next()).await {
            Err(_) => Some((
                Err(std::io::Error::other(
                    "the Remote said nothing for too long",
                )),
                None,
            )),
            Ok(None) => None,
            Ok(Some(Ok(chunk))) => Some((Ok(chunk), Some(body))),
            Ok(Some(Err(error))) => Some((Err(std::io::Error::other(error)), None)),
        }
    })
}

/// `body`, ended with an error where any one event of it — its lines up to
/// the blank line ending it, however the chunks it arrives in fall — runs
/// past `budget` bytes, so no event is held whole that a Remote — faulty, or
/// worse — says too much in.
fn within_event_budget(
    body: impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static,
    budget: usize,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static {
    body.scan(EventFraming::default(), move |framing, chunk| {
        futures_util::future::ready(Some(chunk.and_then(|chunk| {
            if framing.take(&chunk, budget) {
                Ok(chunk)
            } else {
                Err(std::io::Error::other("an event ran past the reach budget"))
            }
        })))
    })
}

/// Where an event stream stands between events: how many bytes of the event
/// under way have arrived, and whether the last of them ended a line.
#[derive(Debug, Default)]
struct EventFraming {
    event: usize,
    after_line: bool,
}

impl EventFraming {
    /// Takes `chunk` in, answering whether every event it completes or
    /// carries on stays within `budget`. A line ends at a line feed, a
    /// carriage return before one being part of it, and a line ending with
    /// nothing on it ends the event.
    fn take(&mut self, chunk: &[u8], budget: usize) -> bool {
        for byte in chunk {
            match byte {
                b'\n' if self.after_line => {
                    self.event = 0;
                    self.after_line = false;
                    continue;
                }
                b'\n' => self.after_line = true,
                b'\r' => {}
                _ => self.after_line = false,
            }
            self.event += 1;
            if self.event > budget {
                return false;
            }
        }
        true
    }
}

/// Why the whole of an answer was not read.
#[derive(Debug, Eq, PartialEq)]
enum Unread {
    /// It broke off before it ended.
    Broken,
    /// It ran past the budget, and was read no further.
    PastBudget,
}

/// The whole of `body`, read no further than `budget` bytes: one running past
/// it is never held whole.
async fn read_within(body: Body, budget: usize) -> Result<Vec<u8>, Unread> {
    let mut chunks = body.into_data_stream();
    let mut read = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| Unread::Broken)?;
        if chunk.len() > budget - read.len() {
            return Err(Unread::PastBudget);
        }
        read.extend_from_slice(&chunk);
    }
    Ok(read)
}

/// What a Remote that answered with `status` rather than what was asked is
/// said to have answered.
fn failed_with(status: StatusCode) -> String {
    match status.canonical_reason() {
        Some(reason) => format!("it answered with an error, {} {reason}", status.as_u16()),
        None => format!("it answered with an error, {}", status.as_u16()),
    }
}

/// The Servers a listing ranges over: one Origin, or Everywhere — this Server
/// and every Remote it is paired with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Origins {
    One(Outlook),
    Everywhere,
}

/// What a read gathered from the Origins it ranged over.
#[derive(Debug)]
pub(crate) struct Gathered<T> {
    /// What each Origin that answered gave: this Server's first, then each
    /// Remote's in the order they were paired.
    pub(crate) answered: Vec<(Outlook, T)>,
    /// Every Remote that did not answer, saying why.
    pub(crate) unanswered: Vec<SilentRemote>,
}

/// A paired Remote that gave a read nothing, and why, said in a sentence the
/// reader can pass on.
#[derive(Debug)]
pub(crate) struct SilentRemote {
    pub(crate) name: String,
    silence: Silence,
}

impl SilentRemote {
    fn new(name: &str, silence: Silence) -> Self {
        Self {
            name: name.to_owned(),
            silence,
        }
    }

    /// For tests: the remote `name`, too old for this Server, so nothing
    /// was asked of it.
    #[cfg(test)]
    pub(crate) fn behind(name: &str) -> Self {
        Self::new(name, Silence::Behind)
    }

    /// For tests: the remote `name`, which stopped answering once asked, so
    /// it may have acted all the same.
    #[cfg(test)]
    pub(crate) fn broke_off(name: &str) -> Self {
        Self::new(name, Silence::BrokeOff)
    }

    /// Whether its name was paired anew, to another key, while it was asked.
    pub(crate) fn is_repaired(&self) -> bool {
        matches!(self.silence, Silence::Repaired)
    }

    /// Whether it refused this Server's key: its user ended the Pairing on
    /// their side.
    pub(crate) fn is_revoked(&self) -> bool {
        matches!(self.silence, Silence::Revoked)
    }

    /// Whether it answered that it holds nothing by what was asked.
    pub(crate) fn holds_no_such_session(&self) -> bool {
        matches!(self.silence, Silence::NotHeld)
    }

    /// What it refused this Server for, where it gave nothing since this
    /// Server may not do there what was asked. It answers, and its Pairing
    /// stands.
    pub(crate) fn forbidden(&self) -> Option<&PeerRefusal> {
        match &self.silence {
            Silence::Forbidden(refusal) => Some(refusal),
            _ => None,
        }
    }

    /// Whether it is older than what was asked of it: too old to be spoken
    /// with at all, or answering that it knows no such thing.
    pub(crate) fn is_too_old(&self) -> bool {
        matches!(self.silence, Silence::Behind | Silence::TooOld)
    }

    /// Whether an act asked of the Remote may have been done there all the
    /// same: it was asked, and then did not answer, or answered so it could
    /// not be read. An act never carried there was never done.
    pub(crate) fn may_have_acted(&self) -> bool {
        match self.silence {
            Silence::Unreachable
            | Silence::UnreachableReason(_)
            | Silence::Revoked
            | Silence::Behind
            | Silence::Ahead
            | Silence::TooOld
            | Silence::Forbidden(_)
            | Silence::NotHeld => false,
            Silence::BrokeOff
            | Silence::TimedOut(_)
            | Silence::PastBudget(_)
            | Silence::Repaired
            | Silence::Failed(_) => true,
        }
    }
}

/// Why a Remote gave a read nothing.
#[derive(Debug)]
enum Silence {
    /// It could not be reached at any address it was paired at, so nothing
    /// asked of it reached it.
    Unreachable,
    /// It could not be reached for a specific actionable reason (such as a
    /// stopped or missing WSL2 distro), so nothing asked of it reached it.
    UnreachableReason(String),
    /// It was asked, and stopped answering before its answer was whole.
    BrokeOff,
    /// It was reached, but said nothing within the reach timeout.
    TimedOut(Duration),
    /// It refused this Server's key: its user ended the Pairing on their
    /// side.
    Revoked,
    /// It is older than this Server still speaks with, so nothing was asked
    /// of it: Shaman there needs updating.
    Behind,
    /// It no longer speaks with a Server as old as this one, and refused
    /// what was asked: Shaman here needs updating.
    Ahead,
    /// It answered that it knows no such thing as what was asked: it is
    /// older than that, and Shaman there needs updating.
    TooOld,
    /// It answered with more than the reach budget, in bytes.
    PastBudget(usize),
    /// Its name was paired anew, to another key, while it was asked.
    Repaired,
    /// It answered that this Server may not do what was asked there
    /// (ADR-0106).
    Forbidden(PeerRefusal),
    /// It answered that it holds no Session by the one asked for.
    NotHeld,
    /// It answered, but not with what was asked, for the reason given.
    Failed(String),
}

impl fmt::Display for SilentRemote {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = &self.name;
        match &self.silence {
            Silence::Unreachable => write!(
                formatter,
                "The remote `{name}` is not answering: Shaman could not reach it at any address it \
                 was paired at."
            ),
            Silence::UnreachableReason(reason) => {
                write!(formatter, "The remote `{name}` is not answering: {reason}.")
            }
            Silence::BrokeOff => write!(
                formatter,
                "The remote `{name}` stopped answering once it had been asked."
            ),
            Silence::TimedOut(timeout) => write!(
                formatter,
                "The remote `{name}` is not answering: it said nothing within {}.",
                spelled_duration(*timeout)
            ),
            Silence::Revoked => write!(
                formatter,
                "The remote `{name}` refused this Shaman server's key: its user has ended the \
                 Pairing on their side, and reaching it again takes a new Invite."
            ),
            Silence::Behind => write!(
                formatter,
                "The remote `{name}` runs a Shaman too old for this server to work with, so nothing \
                 was asked of it; it works again once Shaman there is updated."
            ),
            Silence::Ahead => write!(
                formatter,
                "The remote `{name}` no longer works with a Shaman as old as this server's, so it \
                 refused what was asked; it works again once Shaman here is updated."
            ),
            Silence::TooOld => write!(
                formatter,
                "The remote `{name}` is too old for this: it does not know what was asked, and \
                 knows it once Shaman there is updated."
            ),
            Silence::PastBudget(budget) => write!(
                formatter,
                "The remote `{name}` answered with more than the {} this server reads of one \
                 answer from a remote, so nothing it said was read.",
                spelled_bytes(*budget)
            ),
            Silence::Forbidden(refusal) => write!(
                formatter,
                "The remote `{name}` refused this: {}",
                refusal.message
            ),
            Silence::NotHeld => write!(
                formatter,
                "The remote `{name}` holds no such session any longer."
            ),
            Silence::Repaired => write!(
                formatter,
                "The remote `{name}` was paired anew while it was asked, so what it said is not \
                 this Pairing's; ask again."
            ),
            Silence::Failed(reason) => {
                write!(formatter, "The remote `{name}` could not answer: {reason}.")
            }
        }
    }
}

/// `duration` as a sentence says it: in whole seconds, or in milliseconds
/// under a second.
fn spelled_duration(duration: Duration) -> String {
    match duration.as_secs() {
        0 => format!("{} milliseconds", duration.as_millis()),
        1 => "a second".to_owned(),
        seconds => format!("{seconds} seconds"),
    }
}

/// `bytes` as a sentence says it: in whole MiB or KiB where it is some.
fn spelled_bytes(bytes: usize) -> String {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * KIB;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= KIB && bytes.is_multiple_of(KIB) {
        format!("{} KiB", bytes / KIB)
    } else {
        format!("{bytes} bytes")
    }
}

/// Why a read at an Origin was refused before anything was read.
#[derive(Debug)]
pub(crate) enum OriginRefusal {
    /// This Server is paired with no Remote by the name given.
    UnknownRemote(String),
    /// The Remote named did not answer.
    Silent(SilentRemote),
}

impl OriginRefusal {
    /// Whether an act refused so may have been done at the Remote all the
    /// same: it reached the Remote, and the answer was never read.
    pub(crate) fn may_have_acted(&self) -> bool {
        match self {
            Self::Silent(silent) => silent.may_have_acted(),
            Self::UnknownRemote(_) => false,
        }
    }

    /// Whether the Remote answered, with more than this Server reads of one
    /// answer from a Remote.
    pub(crate) fn is_past_budget(&self) -> bool {
        self.budget_past().is_some()
    }

    /// The most this Server reads of one answer from a Remote, spelled as a
    /// sentence says it, where the Remote answered with more than that.
    pub(crate) fn budget_past(&self) -> Option<String> {
        match self {
            Self::Silent(SilentRemote {
                silence: Silence::PastBudget(budget),
                ..
            }) => Some(spelled_bytes(*budget)),
            _ => None,
        }
    }
}

/// Why an act at a Remote was refused, before or after the Remote was asked.
/// Either way nothing is kept to ask it again: a Sidekick acting on a Remote
/// that does not answer is told so, and asks again once it does.
#[derive(Debug)]
pub(crate) enum RemoteActRefusal {
    /// The Remote could not be asked, or did not answer.
    Origin(OriginRefusal),
    /// The Remote refused the act, saying why, by the code it gave where it
    /// gave one.
    Refused {
        remote: String,
        reason: Refusal,
        code: Option<SessionErrorCode>,
    },
}

/// What a Remote that refused an act said of why.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// It said why, in its own words.
    Said(String),
    /// It answered with an error and no words, as given.
    Failed(String),
}

impl RemoteActRefusal {
    /// The name of the Remote the act was asked of.
    pub(crate) fn remote(&self) -> &str {
        match self {
            Self::Origin(OriginRefusal::UnknownRemote(name))
            | Self::Refused { remote: name, .. } => name,
            Self::Origin(OriginRefusal::Silent(silent)) => &silent.name,
        }
    }

    /// Whether the act may have been done at the Remote all the same: it was
    /// carried there, and the Remote's answer to it was never read.
    pub(crate) fn may_have_acted(&self) -> bool {
        match self {
            Self::Origin(refusal) => refusal.may_have_acted(),
            Self::Refused { .. } => false,
        }
    }

    /// Whether the Remote refused the act for want of a Capability this Server
    /// does not hold there.
    pub(crate) fn lacks_capability(&self) -> bool {
        matches!(
            self,
            Self::Refused {
                code: Some(SessionErrorCode::PeerCapabilityRequired),
                ..
            }
        )
    }

    /// Whether the Remote refused the act for holding no such Session.
    pub(crate) fn is_session_not_found(&self) -> bool {
        matches!(
            self,
            Self::Refused {
                code: Some(SessionErrorCode::SessionNotFound),
                ..
            }
        )
    }
}

impl From<OriginRefusal> for RemoteActRefusal {
    fn from(refusal: OriginRefusal) -> Self {
        Self::Origin(refusal)
    }
}

/// Why a Remote gave a read of it nothing.
#[derive(Debug)]
pub(super) enum RemoteReadFailure {
    Origin(OriginRefusal),
    /// The Remote holds no Session by the identity asked for.
    SessionNotFound,
    /// The Remote holds the Session asked for, but could not read what it
    /// stored of it.
    SessionUnreadable,
}

impl From<OriginRefusal> for RemoteReadFailure {
    fn from(refusal: OriginRefusal) -> Self {
        Self::Origin(refusal)
    }
}

impl From<SilentRemote> for OriginRefusal {
    fn from(silent: SilentRemote) -> Self {
        Self::Silent(silent)
    }
}

impl From<SilentRemote> for RemoteReadFailure {
    fn from(silent: SilentRemote) -> Self {
        Self::Origin(OriginRefusal::Silent(silent))
    }
}

impl RemoteReadFailure {
    /// The failure as one of a listing, which asks for no Session by its
    /// identity and so is never told of one.
    fn of_listing(self, name: &str) -> OriginRefusal {
        match self {
            Self::Origin(refusal) => refusal,
            Self::SessionNotFound | Self::SessionUnreadable => OriginRefusal::Silent(
                SilentRemote::new(name, Silence::Failed("it answered of a Session".to_owned())),
            ),
        }
    }
}

/// Why reading one Session at its Origin was refused.
#[derive(Debug)]
pub(crate) enum SessionReadRefusal {
    Origin(OriginRefusal),
    /// The Origin holds no Session by that identity.
    NotFound,
    /// The Origin holds the Session, but could not read what it stored of it.
    Unreadable,
    /// This Server could not bring the Session into memory from its own
    /// storage.
    Unloadable,
    /// What the read asks of the Session on the Remote `remote` would answer
    /// with more than this Server reads of one answer from a Remote —
    /// `budget`, spelled as a sentence says it — so the Remote did not send
    /// it.
    TooLarge {
        remote: String,
        budget: String,
    },
}

impl SessionOperations {
    /// Every Remote this Server is paired with, by name, in the order paired,
    /// and whether each answers now, saying why not of one that does not.
    /// Every Remote is asked at once, each given the reach timeout, and one
    /// unpaired while they were asked is not named at all.
    pub(crate) async fn remote_answers(
        &self,
    ) -> Vec<(String, Result<Option<RemoteHostInfo>, SilentRemote>)> {
        let remotes = self.remotes.paired();
        let answers = join_all(
            remotes
                .iter()
                .map(|remote| self.remotes.answers(&remote.name)),
        )
        .await;
        remotes
            .into_iter()
            .zip(answers)
            .filter_map(
                |(remote, answer)| match self.remotes.still_paired(&remote).and(answer) {
                    Ok(host) => Some((remote.name, Ok(host))),
                    Err(OriginRefusal::Silent(silent)) => Some((remote.name, Err(silent))),
                    Err(OriginRefusal::UnknownRemote(_)) => None,
                },
            )
            .collect()
    }

    /// Where a read of a Session at `origin` is made from: the Remote it
    /// lives on, if any, this Server's own key, and every Remote this Server
    /// is paired with by name and key — so the reading names each Server the
    /// Session refers to as this Server reaches it.
    pub(crate) fn read_at(&self, origin: &Outlook) -> ReadAt {
        ReadAt {
            origin: origin.remote_name().map(str::to_owned),
            own_fingerprint: self.remotes.own_fingerprint(),
            remotes: self
                .remotes
                .paired()
                .into_iter()
                .map(|remote| KnownRemote {
                    name: remote.name,
                    fingerprint: remote.fingerprint,
                })
                .collect(),
        }
    }

    /// The top-level Sessions at `origins`, as each Origin lists them.
    pub(crate) async fn sessions_in(
        &self,
        origins: &Origins,
    ) -> Result<Gathered<Vec<SessionListItem>>, OriginRefusal> {
        self.gather(origins, async { self.sessions.list(None) }, SESSIONS_PATH)
            .await
    }

    /// The Providers and Models the Remote `name` hosts, as its own Landing
    /// offers them: what a Subagent spawned there may run on. Refused as a
    /// listing of that Remote is.
    pub(crate) async fn remote_model_catalog(
        &self,
        name: &str,
    ) -> Result<ModelCatalog, OriginRefusal> {
        let remote = self.remotes.named(name)?;
        let read = self.remotes.get(name, MODELS_PATH).await;
        self.remotes.still_paired(&remote)?;
        read.map_err(|failure| failure.of_listing(name))
    }

    /// The paths the Remote `name` spells its own Workspaces in for its own
    /// Clients, its Sidekick Workspace's among them, which the listing it
    /// gives an Agent leaves out; `None` where it could not be read.
    pub(crate) async fn remote_workspace_paths(&self, name: &str) -> Option<WorkspacePaths> {
        let remote = self.remotes.named(name).ok()?;
        let read = self.remotes.get::<Health>(name, HEALTH_PATH).await;
        self.remotes.still_paired(&remote).ok()?;
        read.ok().map(|health| health.workspace_paths.clone())
    }

    /// The Workspaces known at `origins`, as each Origin lists them.
    pub(crate) async fn workspaces_in(
        &self,
        origins: &Origins,
    ) -> Result<Gathered<WorkspaceListing>, OriginRefusal> {
        self.gather(origins, async { self.workspace_listing() }, WORKSPACES_PATH)
            .await
    }

    /// Every Workspace this Server knows, as its Workspace Registry lists
    /// them now, spelled in its own paths: what its `GET /v1/workspaces`
    /// answers, a Peer and the Broker's `list_workspaces` included. It waits
    /// on nothing (ADR 0052): the Workspace Roots are discovered into the
    /// Registry, and every entry's directory read, behind the answer — a
    /// scan still running joined and one only moments old reused — and
    /// whatever they change reaches this Server's Clients on its Session
    /// catalog stream as it lands. An entry whose Repository source control
    /// has read during this run is presented as that Repository is, so one
    /// whose main checkout is not known is named so; one whose directory
    /// was last found unreadable, or whose reading went unanswered too
    /// long, says why it cannot be opened; and one not yet read is listed
    /// as available.
    pub(crate) fn workspace_listing(&self) -> WorkspaceListing {
        // The answer is taken before anything is read behind it, so all
        // that reading moves is pushed after it, and newer.
        let listing = self.workspace_listing_now();
        drop(self.root_discovery.discover());
        self.registry_standing.begin();
        listing
    }

    /// Every Workspace this Server knows, as [`Self::workspace_listing`]
    /// lists them, reading nothing afresh, at the revision this Server gives
    /// it (see [`super::workspace_listings`]): what is pushed whenever it
    /// moves (see [`Self::workspace_listing_changes`]).
    pub(crate) fn workspace_listing_now(&self) -> WorkspaceListing {
        self.workspace_listings
            .give(|| self.workspaces_of_registry(self.registry_standing.remembered()))
    }

    /// Announces whatever may change what [`Self::workspace_listing_now`]
    /// answers from now on.
    pub(crate) fn workspace_listing_changes(&self) -> WorkspaceListingChanges {
        WorkspaceListingChanges {
            registry: self.sessions.registry_changes().follow(),
            repositories: self.source_control.repository_changes().follow(),
            given: self.workspace_listings.follow(),
        }
    }

    /// Every Workspace this Server's Workspace Registry holds now, as
    /// [`Self::workspace_listing`] lists them, but saying of none that it
    /// cannot be opened, nor having anything read afresh: for a Clone just
    /// entered, whose directory has just been made, whatever was found of
    /// one there before.
    pub(crate) fn registered_workspaces(&self) -> Vec<Workspace> {
        self.workspaces_of_registry(HashMap::new())
    }

    /// Every Workspace the Registry holds now, each whose Repository source
    /// control has read during this run presented as that Repository is,
    /// and each `unavailable` names saying why it cannot be opened.
    fn workspaces_of_registry(
        &self,
        mut unavailable: HashMap<WorkspaceId, WorkspaceUnavailability>,
    ) -> Vec<Workspace> {
        let repositories = self.source_control.repositories();
        let mut workspaces = self.sessions.listed_workspaces();
        for workspace in &mut workspaces {
            workspace.unavailable = unavailable.remove(&workspace.id);
            if let Some(repository) = repositories
                .iter()
                .find(|repository| repository.id.workspace_id() == workspace.id)
            {
                workspace.source_control = repository.availability.clone();
                workspace.repository = Some(Box::new(repository.clone()));
            }
        }
        workspaces
    }

    /// What a reading of the Session `session_id` at `origin` finds,
    /// `request` asking for it: its excerpt, taken where the Session lives —
    /// brought into memory there where it was not — with the summary its
    /// listing reads it by, both as they stood in one moment. A Remote's is
    /// what the Remote's own `GET /v1/sessions/{session_id}/reading` answers
    /// through the Pairing, so only the slice asked for crosses it.
    pub(crate) async fn reading_of(
        &self,
        origin: &Outlook,
        session_id: SessionId,
        request: &ReadRequest,
    ) -> Result<SessionReadingAnswer, SessionReadRefusal> {
        match origin {
            Outlook::Local => self.reading_here(session_id, request).await,
            Outlook::Remote(name) => self.remote_reading(name, session_id, request).await,
        }
    }

    /// What a reading of the Session `session_id` held here finds, `request`
    /// asking for it: its excerpt, windowed here, with the summary its
    /// listing reads it by, both as they stood in one moment — what this
    /// Server's `GET /v1/sessions/{session_id}/reading` answers.
    pub(crate) async fn reading_here(
        &self,
        session_id: SessionId,
        request: &ReadRequest,
    ) -> Result<SessionReadingAnswer, SessionReadRefusal> {
        let read = self.session_here(session_id).await?;
        Ok(SessionReadingAnswer {
            reading: agent_reading::excerpt(&read.snapshot, request),
            summary: read.summary,
        })
    }

    /// The Session `session_id` held here, brought into memory as the
    /// Session API brings one, with the summary its listing reads it by,
    /// both as they stood in one moment: what this Server's
    /// `GET /v1/sessions/{session_id}/with-summary` answers.
    pub(crate) async fn session_here(
        &self,
        session_id: SessionId,
    ) -> Result<SnapshotWithSummary, SessionReadRefusal> {
        let _in_use = match self.sessions.hydrate(session_id).await {
            Ok(in_use) => in_use,
            Err(error) => {
                tracing::warn!(%session_id, "a Session read with its summary could not be loaded: {error}");
                return Err(SessionReadRefusal::Unloadable);
            }
        };
        let Some((snapshot, summary)) = self.sessions.snapshot_and_summary(session_id) else {
            let unreadable = self
                .sessions
                .list(None)
                .iter()
                .any(|listed| listed.id() == session_id && listed.readable().is_none());
            return Err(if unreadable {
                SessionReadRefusal::Unreadable
            } else {
                SessionReadRefusal::NotFound
            });
        };
        Ok(SnapshotWithSummary { snapshot, summary })
    }

    /// What a reading of the Session `session_id` on the Remote `name` finds,
    /// `request` asking for it, as the Remote takes it in one moment, asked
    /// of it in one request no larger answered than this Server reads of
    /// one. A read finding the Session there judges a Prompt or Answer this
    /// Server's Sidekicks carried to it and have not yet seen confirmed, by
    /// an outline of its tree, as following the Remote judges it; one
    /// finding it gone lets go of what was owed of it.
    async fn remote_reading(
        &self,
        name: &str,
        session_id: SessionId,
        request: &ReadRequest,
    ) -> Result<SessionReadingAnswer, SessionReadRefusal> {
        let paired = self
            .remotes
            .pairing(name)
            .map_err(SessionReadRefusal::Origin)?;
        let asked = SessionReadingQuery::asking(request, self.remotes.budget());
        let read: Result<SessionReadingAnswer, _> = self
            .remotes
            .get(name, &asked.path_and_query(session_id))
            .await;
        self.remotes
            .still_paired(&paired.remote)
            .map_err(SessionReadRefusal::Origin)?;
        match &read {
            // The outline of its tree judges an act on it whose answer never
            // came back, as following the Remote would (ADR 0049). That read
            // is refused only where the Pairing it went through has ended
            // meanwhile, which refuses this read as it would have before.
            Ok(_)
                if self
                    .sessions
                    .stir_unconfirmed_remote_reports(name, session_id) =>
            {
                self.follow_owed_reports(&paired, false)
                    .await
                    .map_err(SessionReadRefusal::Origin)?;
            }
            Err(RemoteReadFailure::SessionNotFound) => {
                self.sessions.forget_remote_session(name, session_id);
            }
            _ => {}
        }
        read.map_err(|failure| match failure {
            RemoteReadFailure::Origin(refusal) => match refusal.budget_past() {
                Some(budget) => SessionReadRefusal::TooLarge {
                    remote: name.to_owned(),
                    budget,
                },
                None => SessionReadRefusal::Origin(refusal),
            },
            RemoteReadFailure::SessionNotFound => SessionReadRefusal::NotFound,
            RemoteReadFailure::SessionUnreadable => SessionReadRefusal::Unreadable,
        })
    }

    /// What `read` gives at each Origin `origins` ranges over: what `here`
    /// comes to for this Server, awaited only where `origins` ranges over
    /// it, and for a Remote what its Session API answers a `GET` of `path`
    /// with. A read at one Origin that cannot be read is refused, saying
    /// why; one ranging Everywhere asks every Remote at once, while this
    /// Server is read, and names each that did not answer.
    async fn gather<T: DeserializeOwned>(
        &self,
        origins: &Origins,
        here: impl Future<Output = T>,
        path: &str,
    ) -> Result<Gathered<T>, OriginRefusal> {
        let remotes = match origins {
            Origins::One(Outlook::Local) => {
                return Ok(Gathered {
                    answered: vec![(Outlook::Local, here.await)],
                    unanswered: Vec::new(),
                });
            }
            Origins::One(Outlook::Remote(name)) => {
                let remote = self.remotes.named(name)?;
                let read = self.remotes.get(name, path).await;
                self.remotes.still_paired(&remote)?;
                return Ok(Gathered {
                    answered: vec![(
                        Outlook::Remote(name.clone()),
                        read.map_err(|failure| failure.of_listing(name))?,
                    )],
                    unanswered: Vec::new(),
                });
            }
            Origins::Everywhere => self.remotes.paired(),
        };
        let (local, reads) = tokio::join!(
            here,
            join_all(
                remotes
                    .iter()
                    .map(|remote| self.remotes.get_passive(&remote.name, path)),
            )
        );
        let mut gathered = Gathered {
            answered: vec![(Outlook::Local, local)],
            unanswered: Vec::new(),
        };
        // Each Pairing is asked after for every Remote at once, so one that
        // answered and was then unpaired while another was still being asked
        // takes what it said with it, as one whose Pairing has ended leaves
        // Everywhere.
        for (remote, read) in remotes.into_iter().zip(reads) {
            let read = self
                .remotes
                .still_paired(&remote)
                .and_then(|()| read.map_err(|failure| failure.of_listing(&remote.name)));
            match read {
                Ok(read) => gathered.answered.push((Outlook::Remote(remote.name), read)),
                Err(OriginRefusal::Silent(silent)) => gathered.unanswered.push(silent),
                Err(OriginRefusal::UnknownRemote(_)) => {}
            }
        }
        Ok(gathered)
    }
}

/// Whatever may move the Workspace listing a Server pushes: its Workspace
/// Registry's entries, the Sessions that order them, and what was last found
/// of each entry's directory; the Repositories source control has read,
/// which present them; and a listing given at a revision of its own to
/// anyone, an answer included. A change may leave the listing as it was, so
/// whatever pushes it pushes only a listing at a revision it has not.
pub(crate) struct WorkspaceListingChanges {
    registry: watch::Receiver<u64>,
    repositories: watch::Receiver<u64>,
    given: watch::Receiver<WorkspaceListing>,
}

impl WorkspaceListingChanges {
    /// Waits for the next change; an error once nothing is left to change it.
    pub(crate) async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        tokio::select! {
            changed = self.registry.changed() => changed,
            changed = self.repositories.changed() => changed,
            changed = self.given.changed() => changed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_remote_is_named_with_why_in_a_sentence_to_pass_on() {
        let said = |silence| SilentRemote::new("laptop", silence).to_string();
        assert_eq!(
            said(Silence::TimedOut(Duration::from_secs(10))),
            "The remote `laptop` is not answering: it said nothing within 10 seconds."
        );
        assert_eq!(
            said(Silence::TimedOut(Duration::from_millis(150))),
            "The remote `laptop` is not answering: it said nothing within 150 milliseconds."
        );
        assert!(said(Silence::Unreachable).contains("could not reach it at any address"));
        assert!(said(Silence::Revoked).contains("reaching it again takes a new Invite"));
        assert!(said(Silence::Behind).contains("once Shaman there is updated"));
        assert!(said(Silence::Ahead).contains("once Shaman here is updated"));
        assert!(said(Silence::TooOld).contains("once Shaman there is updated"));
        for silence in [Silence::Behind, Silence::Ahead, Silence::TooOld] {
            let words = said(silence).to_lowercase();
            assert!(
                !words.contains("version") && !words.contains("floor"),
                "{words}"
            );
        }
        assert_eq!(
            said(Silence::PastBudget(64 * 1024 * 1024)),
            "The remote `laptop` answered with more than the 64 MiB this server reads of one \
             answer from a remote, so nothing it said was read."
        );
        assert!(said(Silence::Repaired).contains("was paired anew while it was asked"));
        assert_eq!(
            said(Silence::Failed(failed_with(
                StatusCode::INTERNAL_SERVER_ERROR
            ))),
            "The remote `laptop` could not answer: it answered with an error, 500 Internal Server \
             Error."
        );
        assert_eq!(
            said(Silence::BrokeOff),
            "The remote `laptop` stopped answering once it had been asked."
        );
        for silence in [
            Silence::Unreachable,
            Silence::BrokeOff,
            Silence::TimedOut(Duration::from_secs(1)),
            Silence::Revoked,
            Silence::Behind,
            Silence::Ahead,
            Silence::TooOld,
            Silence::PastBudget(1),
            Silence::Repaired,
        ] {
            let sentence = said(silence);
            assert!(
                sentence.starts_with("The remote `laptop`") && sentence.ends_with('.'),
                "{sentence}"
            );
        }
    }

    #[test]
    fn a_budget_is_said_in_the_largest_whole_unit() {
        assert_eq!(spelled_bytes(64 * 1024 * 1024), "64 MiB");
        assert_eq!(spelled_bytes(16 * 1024), "16 KiB");
        assert_eq!(spelled_bytes(1_500), "1500 bytes");
    }

    /// A body arriving in `chunks`.
    fn arriving(chunks: Vec<&'static [u8]>) -> Body {
        Body::from_stream(futures_util::stream::iter(chunks.into_iter().map(
            |chunk| Ok::<_, std::io::Error>(axum::body::Bytes::from_static(chunk)),
        )))
    }

    #[test]
    fn every_event_is_held_to_the_budget_however_its_chunks_fall() {
        let mut framing = EventFraming::default();
        assert!(framing.take(b"data: abc\n", 16));
        assert!(
            framing.take(b"\ndata: de", 16),
            "a blank line split across two chunks ends the event before it"
        );
        assert!(framing.take(b"fghij\n\n", 16), "the next stays within it");
        let mut framing = EventFraming::default();
        assert!(
            !framing.take(b"data: 0123456789\n\ndata: x\n\n", 16),
            "an event past the budget is caught though a later one in the chunk is small"
        );
        let mut framing = EventFraming::default();
        assert!(framing.take(b"data: 0123456\r\n\r\n", 16));
        assert!(
            framing.take(b"data: 0123456\r\n\r\n", 16),
            "a carriage return before a line feed is part of the line"
        );
        let mut framing = EventFraming::default();
        assert!(framing.take(b"data: 01234", 16));
        assert!(
            !framing.take(b"567890", 16),
            "an event under way is held to it across chunks"
        );
    }

    #[tokio::test]
    async fn an_answer_is_read_whole_up_to_the_budget_and_no_further() {
        assert_eq!(
            read_within(arriving(vec![b"abc", b"def"]), 6).await,
            Ok(b"abcdef".to_vec()),
            "an answer as long as the budget is read whole"
        );
        assert_eq!(
            read_within(arriving(vec![b"abc", b"def"]), 5).await,
            Err(Unread::PastBudget),
            "and one a byte past it is not"
        );
        assert_eq!(
            read_within(arriving(vec![b"abcdef"]), 5).await,
            Err(Unread::PastBudget),
            "however it arrives"
        );
        let broken = Body::from_stream(futures_util::stream::iter([
            Ok(axum::body::Bytes::from_static(b"abc")),
            Err(std::io::Error::other("the Remote stopped answering")),
        ]));
        assert_eq!(read_within(broken, 64).await, Err(Unread::Broken));
    }

    #[tokio::test]
    async fn wsl_key_mismatch_never_surfaces_as_revoked_in_ensure_wsl_ready() {
        use std::sync::Arc;
        use uuid::Uuid;

        use crate::{
            pairing::{Identity, IdentityMaterial, PairingProtocol, RedeemerTimings, VmId},
            wsl::{
                WslDistroInfo, WslDistroRecord, WslDistroRunState, WslSupervisorTimings,
                WslWakeState,
                supervisor::testing::{FakeServingBridge, FakeWslHost},
            },
        };

        struct DummyIdentity(IdentityMaterial);

        impl Identity for DummyIdentity {
            fn material(
                &self,
            ) -> futures_util::future::BoxFuture<
                'static,
                std::result::Result<IdentityMaterial, PairingFailure>,
            > {
                let material = self.0.clone();
                Box::pin(async move { Ok(material) })
            }

            fn fingerprint(&self) -> anyhow::Result<Option<String>> {
                Ok(Some(self.0.fingerprint().to_string()))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let vm_id = VmId(Uuid::new_v4());
        let host = FakeWslHost::ready(
            vm_id,
            vec![WslDistroInfo {
                name: "Ubuntu-24.04".to_owned(),
                state: WslDistroRunState::Stopped,
                version: 2,
                is_default: true,
            }],
        );
        let bridge = FakeServingBridge::new();
        let supervisor = WslSupervisor::new(
            "release",
            dir.path(),
            Arc::new(host),
            Arc::new(bridge.clone()),
            WslSupervisorTimings {
                watcher_poll_interval: Duration::from_millis(15),
                wake_timeout: Duration::from_millis(500),
                wake_poll_interval: Duration::from_millis(5),
                probe_timeout: Duration::from_millis(100),
            },
        )
        .unwrap();
        supervisor
            .register_distro(
                WslDistroRecord {
                    distro: "Ubuntu-24.04".to_owned(),
                    remote_name: "Ubuntu-24.04".to_owned(),
                    vsock_port: 0x5348_0001,
                    linux_executable: "/home/user/.local/bin/shaman".to_owned(),
                },
                WslWakeState::Dormant,
            )
            .unwrap();

        let redeemer = Redeemer::new(
            dir.path(),
            PairingProtocol::CURRENT,
            Arc::new(DummyIdentity(IdentityMaterial::fresh())),
            RedeemerTimings::default(),
        )
        .unwrap();
        let reach = RemoteReach::new(
            redeemer,
            Duration::from_secs(2),
            64 * 1024,
            Duration::from_secs(2),
        )
        .with_wsl_supervisor(supervisor);

        // Wrong pin on WSL produces non-revoked silence carrying ADR-0104 guidance.
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Unavailable);
        bridge.set_remote_wrong_pin("Ubuntu-24.04", true);
        let refusal = reach
            .ensure_wsl_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
            .await
            .expect_err("key mismatch should refuse wake");
        match refusal {
            OriginRefusal::Silent(silent) => {
                assert!(
                    !silent.is_revoked(),
                    "WSL key mismatch must never report Silence::Revoked"
                );
                assert!(!silent.may_have_acted());
                let text = silent.to_string();
                assert!(
                    text.contains("different identity key") && text.contains("Remove the remote"),
                    "unexpected silence text: {text}"
                );
            }
            other => panic!("expected OriginRefusal::Silent, got {other:?}"),
        }

        // Genuine authenticated revocation from the pinned server still maps to Silence::Revoked.
        bridge.set_remote_wrong_pin("Ubuntu-24.04", false);
        bridge.set_remote_status("Ubuntu-24.04", RemoteStatus::Revoked);
        let refusal = reach
            .ensure_wsl_ready("Ubuntu-24.04", WakeDemand::ExplicitUser)
            .await
            .expect_err("revoked distro should refuse wake");
        match refusal {
            OriginRefusal::Silent(silent) => {
                assert!(
                    silent.is_revoked(),
                    "genuine authenticated revocation must still report Silence::Revoked"
                );
            }
            other => panic!("expected OriginRefusal::Silent(Revoked), got {other:?}"),
        }
    }
}
