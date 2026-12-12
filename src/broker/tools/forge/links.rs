//! The pull requests and issues a Session links, and the Watches of its pull
//! requests: the calling Session's own, or — for a Sidekick, which has none
//! of its own — one it names, here or on a Remote. No Subagent's and no
//! Sidekick's own Session links anything, whoever asks.

use std::collections::BTreeMap;

use axum::http::Method;
use serde_json::{Value, json};

use super::{
    Asked, ForgeServices,
    reading::{AGENT, within},
    schemas::MOST_LINKED,
    telling,
};
use crate::{
    broker::tools::{BrokerTools, ToolRefusal, origins},
    forge::parse_pull_request_reference,
    protocol::{
        ForgeKind, IssueLinkRequest, IssueLinkSource, LinkPullRequestRequest,
        LinkSessionIssueRequest, Outlook, PullRequestLinkSource, PullRequestRef, PullRequestState,
        PullRequestTarget, PullRequestWatchUntil, SessionId, SessionIssueLink, SessionIssueLinks,
        SessionPullRequestLink, SessionPullRequestLinks, SessionTimestamp,
        UnlinkPullRequestRequest, UnlinkSessionIssueRequest, WatchPullRequestRequest,
    },
    server::{WatchRefusal, operations::Origins},
};

/// The Session whose links a call is of, and where it lives.
struct Linking {
    origin: Outlook,
    session_id: SessionId,
}

impl Linking {
    fn path(&self, rest: &str) -> String {
        format!("/v1/sessions/{}/{rest}", self.session_id)
    }
}

/// What a Session links.
struct Held {
    pull_requests: Vec<SessionPullRequestLink>,
    issues: Vec<SessionIssueLink>,
}

impl Asked<'_> {
    /// Whose links the call is of: its own Session's, or the one a Sidekick
    /// names.
    fn linking(&self) -> Result<Linking, ToolRefusal> {
        if !self.call.profile.is_sidekick() {
            return Ok(Linking {
                origin: Outlook::Local,
                session_id: self.call.caller.session_id(),
            });
        }
        Ok(Linking {
            origin: self.origin()?,
            session_id: self.given.session()?,
        })
    }
}

/// The pull request `url` names, where it names one by its own page.
fn pull_request_at(url: &str) -> Option<PullRequestRef> {
    let read = parse_pull_request_reference(url).filter(|_| url.contains("://"))?;
    PullRequestRef {
        forge: ForgeKind::GitHub,
        host: read.host?,
        repository: read.repository?,
        number: read.number,
    }
    .normalized()
}

/// Which pull request a call letting go of one means by `target`, of those
/// `held`, which the session `holds`: no host is asked, since it can let go of
/// nothing but what it has. One named by its page need not be among them.
fn meant_of(
    held: &[SessionPullRequestLink],
    target: &PullRequestTarget,
    holds: &str,
) -> Result<PullRequestRef, ToolRefusal> {
    if let Some(url) = &target.url {
        return pull_request_at(url).ok_or_else(|| {
            ToolRefusal::new(
                "`url` must be a pull request's own page, such as \
                 https://github.com/owner/name/pull/12.",
            )
        });
    }
    if target.workspace_id.is_some() {
        return Err(ToolRefusal::new(
            "Name the pull request by its `url`, or by its `number` and `repository`: a workspace \
             says nothing of what a session links.",
        ));
    }
    let same = |named: &Option<String>, is: &str| {
        named
            .as_deref()
            .is_none_or(|named| named.trim().eq_ignore_ascii_case(is))
    };
    let meant = held
        .iter()
        .map(|link| &link.pull_request)
        .filter(|held| {
            target.number.is_none_or(|number| held.number == number)
                && same(&target.repository, &held.repository)
                && same(&target.host, &held.host)
        })
        .collect::<Vec<_>>();
    match &meant[..] {
        [one] => Ok((*one).clone()),
        [] => Err(ToolRefusal::new(format!(
            "The session {holds} no such pull request; list_session_pull_requests gives those it \
             links."
        ))),
        _ => Err(ToolRefusal::new(format!(
            "The session {holds} more than one such pull request, so name the one by its `url`, as \
             list_session_pull_requests gives it."
        ))),
    }
}

impl BrokerTools {
    /// What the Session `linking` names links now: refused for one that may
    /// hold no links, wherever it lives.
    async fn held(&self, linking: &Linking) -> Result<Held, ToolRefusal> {
        match &linking.origin {
            Outlook::Local => {
                let pull_requests = self
                    .sessions
                    .pull_request_links(linking.session_id)
                    .map_err(telling::pull_request_link_refusal)?;
                Ok(Held {
                    pull_requests,
                    issues: self.sessions.issue_links(linking.session_id),
                })
            }
            Outlook::Remote(_) => {
                // A listing holds neither a Subagent's Session nor anything
                // but what its Server lists, so one it does not hold has no
                // links to speak of.
                let gathered = self
                    .operations
                    .sessions_in(&Origins::One(linking.origin.clone()))
                    .await
                    .map_err(|refusal| {
                        origins::origin_refusal(refusal, "Its links were not read.")
                    })?;
                gathered
                    .answered
                    .iter()
                    .flat_map(|(_, sessions)| sessions)
                    .find(|session| session.id() == linking.session_id)
                    .and_then(|session| session.readable())
                    .map(|summary| Held {
                        pull_requests: summary.linked_pull_requests.clone(),
                        issues: summary.linked_issues.clone(),
                    })
                    .ok_or_else(|| {
                        ToolRefusal::new(
                            "That remote lists no such session: a subagent's and a sidekick's own \
                             link nothing, and list_sessions gives every other's session_id.",
                        )
                    })
            }
        }
    }

    /// The pull request a call naming one to link or watch means.
    async fn pull_request_meant(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
        target: &PullRequestTarget,
    ) -> Result<PullRequestRef, ToolRefusal> {
        let stand = self.own_stand(asked)?;
        services
            .pull_requests
            .target(target, within(stand.as_ref()), AGENT)
            .await
            .map_err(telling::pull_request_refusal)
    }

    /// Links `pull_request` to the Session `linking` names, as an Agent's
    /// doing, answering every one it links after.
    async fn link_one(
        &self,
        linking: &Linking,
        pull_request: PullRequestRef,
    ) -> Result<Vec<SessionPullRequestLink>, ToolRefusal> {
        let url = Some(pull_request.page());
        match &linking.origin {
            Outlook::Local => self
                .sessions
                .link_pull_request(
                    linking.session_id,
                    SessionPullRequestLink {
                        pull_request,
                        url,
                        source: PullRequestLinkSource::Agent,
                        linked_at: SessionTimestamp(0),
                        snapshot: None,
                        watch: None,
                    },
                )
                .map_err(telling::pull_request_link_refusal),
            Outlook::Remote(remote) => self
                .operations
                .link_at::<SessionPullRequestLinks>(
                    remote,
                    Method::POST,
                    &linking.path("pull-requests"),
                    &LinkPullRequestRequest {
                        pull_request,
                        url,
                        source: PullRequestLinkSource::Agent,
                    },
                )
                .await
                .map(|links| links.linked_pull_requests)
                .map_err(telling::remote_refusal),
        }
    }

    pub(super) async fn link_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let linking = asked.linking()?;
        let target = asked.given.target()?;
        let held = self.held(&linking).await?;
        let pull_request = self.pull_request_meant(services, asked, &target).await?;
        let already = holds(&held.pull_requests, &pull_request);
        let links = self.link_one(&linking, pull_request.clone()).await?;
        if linking.origin == Outlook::Local {
            services.pull_requests.read_linked_behind(&links);
        }
        let mut told = telling::pull_request(&pull_request);
        told["linked"] = json!(true);
        telling::marked(&mut told, "already_linked", already);
        Ok(told)
    }

    pub(super) async fn link_pull_requests(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let linking = asked.linking()?;
        let urls = asked.given.urls("urls", MOST_LINKED)?;
        let mut held = self.held(&linking).await?.pull_requests;
        let mut linked = BTreeMap::<String, Vec<u64>>::new();
        let mut already = BTreeMap::<String, Vec<u64>>::new();
        let mut invalid = Vec::new();
        let mut count = 0;
        for url in urls {
            let Some(pull_request) = pull_request_at(url) else {
                invalid.push(telling::name(url));
                continue;
            };
            let repository = format!("{}/{}", pull_request.host, pull_request.repository);
            let number = pull_request.number;
            let into = if holds(&held, &pull_request) {
                &mut already
            } else {
                held = self.link_one(&linking, pull_request).await.map_err(|why| {
                    ToolRefusal::new(if count == 0 {
                        why.to_string()
                    } else {
                        format!("Linked {count} of them, and then stopped: {why}")
                    })
                })?;
                count += 1;
                &mut linked
            };
            let numbers = into.entry(repository).or_default();
            if !numbers.contains(&number) {
                numbers.push(number);
            }
        }
        if linking.origin == Outlook::Local {
            services.pull_requests.read_linked_behind(&held);
        }
        let mut told = json!({
            "linked": linked,
            "already_linked": already,
            "linked_count": count,
        });
        if !invalid.is_empty() {
            told["invalid_urls"] = json!(invalid);
        }
        Ok(told)
    }

    pub(super) async fn unlink_pull_request(
        &self,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let linking = asked.linking()?;
        let target = asked.given.target()?;
        let held = self.held(&linking).await?;
        let pull_request = meant_of(&held.pull_requests, &target, "links")?;
        let mut told = telling::pull_request(&pull_request);
        if !holds(&held.pull_requests, &pull_request) {
            told["unlinked"] = json!(false);
            told["detail"] = json!("The session did not link it.");
            return Ok(told);
        }
        match &linking.origin {
            Outlook::Local => {
                self.sessions
                    .unlink_pull_request(linking.session_id, &pull_request)
                    .map_err(telling::pull_request_link_refusal)?;
            }
            Outlook::Remote(remote) => {
                self.operations
                    .link_at::<SessionPullRequestLinks>(
                        remote,
                        Method::DELETE,
                        &linking.path("pull-requests"),
                        &UnlinkPullRequestRequest { pull_request },
                    )
                    .await
                    .map_err(telling::remote_refusal)?;
            }
        }
        told["unlinked"] = json!(true);
        Ok(told)
    }

    pub(super) async fn list_session_pull_requests(
        &self,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let held = self.held(&asked.linking()?).await?.pull_requests;
        let mut told = json!({
            "pull_requests": held
                .iter()
                .take(telling::MOST_LISTED)
                .map(telling::linked_pull_request)
                .collect::<Vec<_>>(),
        });
        if !held.is_empty() {
            told["note"] = json!(telling::note(telling::PULL_REQUEST, "on GitHub"));
        }
        Ok(told)
    }

    pub(super) async fn watch_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let until = asked
            .given
            .choice("until", &["checks", "merged"])?
            .map(|until| match until {
                "merged" => PullRequestWatchUntil::Merged,
                _ => PullRequestWatchUntil::Checks,
            });
        let target = asked.given.target()?;
        let session_id = asked.call.caller.session_id();
        self.held(&asked.linking()?).await?;
        let pull_request = self.pull_request_meant(services, asked, &target).await?;
        let answer = services
            .pull_requests
            .watch(
                session_id,
                WatchPullRequestRequest {
                    pull_request: pull_request.clone(),
                    until,
                },
                AGENT,
                // An Agent here watches for its own Session alone.
                None,
            )
            .await
            .map_err(|refusal| match refusal {
                WatchRefusal::Link(refusal) => telling::pull_request_link_refusal(refusal),
                WatchRefusal::Forge(error) => telling::forge_refusal(&error),
                WatchRefusal::PastCeiling(past) => ToolRefusal::new(past.to_string()),
            })?;
        let mut told = telling::pull_request(&pull_request);
        if let Some(state) = answer.already_ended_state {
            told["watching"] = json!(false);
            told["detail"] = json!(match state {
                PullRequestState::Merged => "It is merged already, so there is nothing to watch.",
                _ => "It is closed already, so there is nothing to watch.",
            });
            return Ok(told);
        }
        told["watching"] = json!(true);
        let until = answer
            .linked_pull_requests
            .iter()
            .find(|link| link.pull_request.same_as(&pull_request))
            .and_then(|link| link.watch.as_ref())
            .map(|watch| telling::word(&watch.until));
        telling::with(&mut told, "until", until);
        told["next"] = json!(
            "Shaman wakes you with what becomes of it, so end your turn once nothing else is left \
             to do, and do not ask again how it stands."
        );
        Ok(told)
    }

    pub(super) async fn unwatch_pull_request(
        &self,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let target = asked.given.target()?;
        let held = self.held(&asked.linking()?).await?;
        let names_none = target.url.is_none() && target.number.is_none();
        let meant = held
            .pull_requests
            .iter()
            // One left unnamed is the one watched.
            .filter(|link| !names_none || link.watch.is_some())
            .cloned()
            .collect::<Vec<_>>();
        let pull_request = meant_of(
            &meant,
            &target,
            if names_none { "watches" } else { "links" },
        )?;
        let watched = held
            .pull_requests
            .iter()
            .any(|link| link.watch.is_some() && link.pull_request.same_as(&pull_request));
        self.sessions
            .unwatch_pull_request(asked.call.caller.session_id(), &pull_request)
            .map_err(telling::pull_request_link_refusal)?;
        let mut told = telling::pull_request(&pull_request);
        told["watching"] = json!(false);
        if !watched {
            told["detail"] = json!("It was not being watched.");
        }
        Ok(told)
    }

    pub(super) async fn link_issue(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let linking = asked.linking()?;
        let held = self.held(&linking).await?;
        let issue = self.issue_meant(services, asked).await?;
        let already = held.issues.iter().any(|link| link.issue.same_issue(&issue));
        let request = LinkSessionIssueRequest {
            link: IssueLinkRequest {
                issue: issue.clone(),
                display_key: None,
                title: None,
                url: None,
            },
            source: IssueLinkSource::Agent,
        };
        let links = match &linking.origin {
            Outlook::Local => self
                .operations
                .link_session_issue(linking.session_id, request, AGENT)
                .await
                .map_err(telling::issue_link_refusal)?,
            Outlook::Remote(remote) => {
                self.operations
                    .link_at::<SessionIssueLinks>(
                        remote,
                        Method::POST,
                        &linking.path("issues"),
                        &request,
                    )
                    .await
                    .map_err(telling::remote_refusal)?
                    .links
            }
        };
        // An issue since moved to another repository is linked by where it
        // is now, so one not found as it was asked for is the latest linked.
        let link = links
            .iter()
            .find(|link| link.issue.same_issue(&issue))
            .or(links.last())
            .ok_or_else(|| ToolRefusal::new("The issue was not linked."))?;
        let mut told = telling::linked_issue(link);
        told["note"] = json!(telling::note(telling::ISSUE, "on its tracker"));
        told["linked"] = json!(true);
        telling::marked(&mut told, "already_linked", already);
        Ok(told)
    }

    pub(super) async fn unlink_issue(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let linking = asked.linking()?;
        let held = self.held(&linking).await?;
        let issue = self.issue_meant(services, asked).await?;
        let mut told = json!({
            "scope": telling::name(&issue.scope),
            "key": telling::name(&issue.key),
        });
        if !held.issues.iter().any(|link| link.issue.same_issue(&issue)) {
            told["unlinked"] = json!(false);
            told["detail"] = json!("The session did not link it.");
            return Ok(told);
        }
        match &linking.origin {
            Outlook::Local => {
                self.operations
                    .unlink_session_issue(linking.session_id, &issue)
                    .await
                    .map_err(telling::issue_link_refusal)?;
            }
            Outlook::Remote(remote) => {
                self.operations
                    .link_at::<SessionIssueLinks>(
                        remote,
                        Method::DELETE,
                        &linking.path("issues"),
                        &UnlinkSessionIssueRequest { issue },
                    )
                    .await
                    .map_err(telling::remote_refusal)?;
            }
        }
        told["unlinked"] = json!(true);
        Ok(told)
    }

    pub(super) async fn list_session_issues(
        &self,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let held = self.held(&asked.linking()?).await?.issues;
        let mut told = json!({
            "issues": held
                .iter()
                .take(telling::MOST_LISTED)
                .map(telling::linked_issue)
                .collect::<Vec<_>>(),
        });
        if !held.is_empty() {
            told["note"] = json!(telling::note(telling::ISSUE, "on its tracker"));
        }
        Ok(told)
    }
}

fn holds(links: &[SessionPullRequestLink], pull_request: &PullRequestRef) -> bool {
    links
        .iter()
        .any(|link| link.pull_request.same_as(pull_request))
}
