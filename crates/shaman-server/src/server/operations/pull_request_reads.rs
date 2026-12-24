//! Reading the pull request a Session is begun on, checked out, which its
//! first Turn is told of (ADR-0109).

use std::time::Duration;

use super::SessionOperations;
use crate::{
    forge::{BatchPolicy, Forge, Priority},
    protocol::{PullRequestLinkSource, SessionPullRequestLink},
    provider::{PullRequestContext, PullRequestDescription},
};

/// The Forge a Session's pull request is read of, and the longest its
/// beginning waits on what it says: past that, it begins knowing what its link
/// says.
#[derive(Clone)]
pub(super) struct PullRequestReads {
    pub(super) forge: Forge,
    pub(super) budget: Duration,
}

impl SessionOperations {
    /// What the first Turn of a Session begun with `links` tells its Agent
    /// of the pull request it was checked out to work on, where it was: its
    /// snapshot read afresh where it can be, onto its link too, and its
    /// description beside it. A Forge that does not answer in time keeps no
    /// Session from beginning: its Agent is told what the link says, and that
    /// the description could not be read.
    pub(super) async fn read_checked_out_pull_request(
        &self,
        links: &mut [SessionPullRequestLink],
    ) -> Option<PullRequestContext> {
        let link = links
            .iter_mut()
            .find(|link| link.source == PullRequestLinkSource::Checkout)?;
        link.pull_request = link.pull_request.normalized()?;
        link.url = Some(link.pull_request.page());
        let mut description = None;
        let mut broker = self.settings.borrow().settings.broker.enabled;
        if let Some(PullRequestReads { forge, budget }) = &self.pull_requests {
            broker = broker && forge.any_host_enabled();
            let read = forge.pull_request(
                &link.pull_request,
                Priority::Interactive,
                BatchPolicy::INTERACTIVE,
            );
            match tokio::time::timeout(*budget, read).await {
                Ok(Ok(read)) => {
                    let detail = read.into_value();
                    link.snapshot = Some(detail.snapshot);
                    link.url = Some(detail.url);
                    description = Some(PullRequestDescription::of(&detail.body, detail.body_bytes));
                }
                Ok(Err(error)) => {
                    tracing::info!("a Session begins without its pull request's details: {error}");
                }
                Err(_) => tracing::info!(
                    "a Session begins without its pull request's details: not in time"
                ),
            }
        }
        PullRequestContext::of_link(link, description, broker)
    }
}
