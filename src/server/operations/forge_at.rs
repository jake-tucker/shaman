//! A Remote's pull requests and issues as a Sidekick here reads and links
//! them (ADR-0112): asked of that Remote's own Session API through the
//! Pairing, with that Server's own Forge Hosts and credentials, and never of
//! its Broker. Nothing here changes anything on a Forge: what a Sidekick may
//! change of one is a Session's links alone.

use axum::http::Method;
use futures_util::future::join_all;
use serde::{Serialize, de::DeserializeOwned};

use super::{
    Gathered, OriginRefusal, SessionOperations,
    origins::{Paired, RemoteActRefusal},
};
use crate::protocol::{IssueListRequest, IssueListing, Outlook};

impl SessionOperations {
    /// What the Remote `name` answers a `POST` of `body` to `path` with,
    /// which changes nothing there: given as long as a Forge may take to
    /// answer it.
    pub(crate) async fn ask_forge_at<T: DeserializeOwned>(
        &self,
        name: &str,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, RemoteActRefusal> {
        self.remotes
            .while_a_forge_answers()
            .post_for_act(name, path, body)
            .await
    }

    /// What the Remote `name` answers a `GET` of `path` with.
    pub(crate) async fn read_forge_at<T: DeserializeOwned>(
        &self,
        name: &str,
        path: &str,
    ) -> Result<T, RemoteActRefusal> {
        self.remotes
            .while_a_forge_answers()
            .read_for_act(name, path)
            .await
    }

    /// Changes a link of a Session on the Remote `name`: `method` of `path`,
    /// `body` with it, answered with what the Session links after.
    pub(crate) async fn link_at<T: DeserializeOwned>(
        &self,
        name: &str,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, RemoteActRefusal> {
        self.remotes
            .while_a_forge_answers()
            .ask_as_peer(name, method, path, Some(body))
            .await?
            .read()
    }

    /// What every Remote `asked` names answers its own request with, each
    /// asked at once and none woken to be: those that did not answer named
    /// apart. A name of no Remote paired now is passed over, as a Remote
    /// unpaired while it was asked is.
    pub(crate) async fn issues_listed_by(
        &self,
        asked: Vec<(String, IssueListRequest)>,
    ) -> Gathered<IssueListing> {
        let reach = self.remotes.while_a_forge_answers();
        let read = join_all(asked.into_iter().map(|(name, request)| {
            let reach = reach.clone();
            async move {
                let listed = reach
                    .post_passive(&name, crate::protocol::ISSUE_LIST_PATH, &request)
                    .await;
                (name, listed)
            }
        }))
        .await;
        let mut gathered = Gathered {
            answered: Vec::new(),
            unanswered: Vec::new(),
        };
        for (name, listed) in read {
            match listed {
                Ok(listing) => gathered.answered.push((Outlook::Remote(name), listing)),
                Err(OriginRefusal::Silent(silent)) => gathered.unanswered.push(silent),
                Err(OriginRefusal::UnknownRemote(_)) => {}
            }
        }
        gathered
    }

    /// The names of the Remotes this Server is paired with, in the order
    /// paired.
    pub(crate) fn remote_names(&self) -> Vec<String> {
        self.remotes
            .all_paired()
            .into_iter()
            .map(|Paired { remote, .. }| remote.name)
            .collect()
    }
}
