//! What ties an issue to Sessions: those linking it on every Server this
//! Client reaches, the top-level Sessions it may be linked to, and the
//! Session begun from it.

use shaman_protocol::{
    IssueLinkRequest, IssueLinkSource, IssueLinkedSession, IssueLinkedSessionsRequest,
    LinkSessionIssueRequest, Outlook, SessionReference, SessionSummary, SessionTimestamp,
    UnlinkSessionIssueRequest,
};

use super::{
    IssueAt, IssueFailure, IssuesBrowser, IssuesOutcome, IssuesRequest, IssuesResponse,
    IssuesSheet, Pending, StartFromIssue, canonical, plain,
};
use crate::status::StatusRole;

/// The Sessions of one Server linking an issue.
#[derive(Clone, Debug, Default)]
pub(super) struct LinkedSessions {
    sessions: Vec<IssueLinkedSession>,
    reading: Option<u64>,
    fresh: bool,
    /// As [`super::reader::HeldIssue`] has of its detail.
    written_through: u64,
}

impl LinkedSessions {
    pub(super) fn make_stale(&mut self) {
        self.fresh = false;
    }

    pub(super) fn forget_owed(&mut self) {
        self.reading = None;
    }
}

/// One Server's top-level Sessions, as the link sheet offers them.
#[derive(Clone, Debug, Default)]
pub(super) struct ServerSessions {
    sessions: Vec<SessionSummary>,
    reading: Option<u64>,
    failure: Option<String>,
}

/// A Session linking the selected issue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedSessionReading {
    pub session: SessionReference,
    pub title: String,
    pub source: IssueLinkSource,
    pub linked_at: SessionTimestamp,
    /// Whether its link is being changed.
    pub changing: bool,
}

/// The Sessions the selected issue may be linked to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkSheet {
    /// The issue to link.
    pub(super) at: IssueAt,
    pub query: String,
    pub cursor: usize,
    /// Why the last link was not changed.
    pub failure: Option<String>,
}

/// One row of the link sheet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkRow {
    pub session: SessionReference,
    pub title: String,
    pub linked: bool,
    pub changing: bool,
    pub focused: bool,
}

impl IssuesBrowser {
    /// Reads which Sessions of each Server link `at`, where that is not held.
    pub(super) fn read_linked(&mut self, at: &IssueAt) {
        for server in self.origins.clone() {
            let wanted = self
                .details
                .get(at)
                .and_then(|held| held.linked.get(&server))
                .is_none_or(|linked| !linked.fresh && linked.reading.is_none());
            if !wanted {
                continue;
            }
            let id = self.ask(
                &server,
                Pending::Linked(at.clone(), server.clone()),
                IssuesRequest::LinkedSessions(IssueLinkedSessionsRequest {
                    issues: vec![at.issue.clone()],
                }),
            );
            if let Some(held) = self.details.get_mut(at) {
                let linked = held.linked.entry(server).or_default();
                linked.reading = Some(id);
                linked.fresh = true;
            }
        }
    }

    pub(super) fn take_linked(
        &mut self,
        id: u64,
        at: &IssueAt,
        server: &Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let Some(linked) = self
            .details
            .get_mut(at)
            .and_then(|held| held.linked.get_mut(server))
            .filter(|linked| linked.reading == Some(id))
        else {
            return;
        };
        linked.reading = None;
        // Begun before a link was changed, it may not know of the change.
        if linked.written_through >= id {
            linked.fresh = false;
            return;
        }
        // A Server that cannot say links nothing as far as is known.
        if let Ok(IssuesResponse::LinkedSessions(read)) = result {
            linked.sessions = read
                .entries
                .into_iter()
                .filter(|entry| canonical(&entry.issue) == canonical(&at.issue))
                .flat_map(|entry| entry.sessions)
                .collect();
        }
    }

    /// A Session on `origin`'s Server was linked to an issue or let go of
    /// one, by whoever did it: which Sessions link the issue shown is read
    /// again.
    pub fn links_changed(&mut self, origin: &Outlook) {
        for held in self.details.values_mut() {
            if let Some(linked) = held.linked.get_mut(origin) {
                linked.make_stale();
            }
        }
        if self.open {
            self.read_selected();
        }
    }

    /// The Sessions linking the selected issue, this machine's first and the
    /// latest linked first on each.
    pub fn linked_sessions(&self) -> Vec<LinkedSessionReading> {
        self.selected()
            .map(|at| self.sessions_linking(&at))
            .unwrap_or_default()
    }

    fn sessions_linking(&self, at: &IssueAt) -> Vec<LinkedSessionReading> {
        let Some(held) = self.details.get(at) else {
            return Vec::new();
        };
        held.linked
            .iter()
            .flat_map(|(origin, linked)| {
                let mut sessions = linked.sessions.iter().collect::<Vec<_>>();
                sessions.sort_by_key(|session| std::cmp::Reverse(session.linked_at));
                sessions.into_iter().map(|linked| {
                    let session = SessionReference::new(origin.clone(), linked.session_id);
                    LinkedSessionReading {
                        title: plain::one_line(&linked.title),
                        source: linked.source,
                        linked_at: linked.linked_at,
                        changing: self.linking.contains_key(&session),
                        session,
                    }
                })
            })
            .collect()
    }

    /// Opens the Sessions the selected issue may be linked to, read afresh
    /// from every Server.
    pub fn open_link_sheet(&mut self) {
        let Some(at) = self.selected() else {
            return;
        };
        self.stay();
        self.opening = None;
        self.notice = None;
        self.set_aside_writing();
        self.sheet = Some(IssuesSheet::Link(LinkSheet {
            at,
            query: String::new(),
            cursor: 0,
            failure: None,
        }));
        for server in self.origins.clone() {
            let id = self.ask(
                &server,
                Pending::Sessions(server.clone()),
                IssuesRequest::Sessions,
            );
            let sessions = self.sessions.entry(server).or_default();
            sessions.reading = Some(id);
            sessions.failure = None;
        }
    }

    pub(super) fn take_sessions(
        &mut self,
        id: u64,
        origin: &Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let now = self.now();
        let Some(sessions) = self
            .sessions
            .get_mut(origin)
            .filter(|sessions| sessions.reading == Some(id))
        else {
            return;
        };
        sessions.reading = None;
        match answered!(result, Sessions) {
            Ok(read) => {
                // An Issue Link belongs to a top-level Session.
                sessions.sessions = read
                    .into_iter()
                    .filter(|summary| !summary.session.is_subagent())
                    .collect();
                sessions
                    .sessions
                    .sort_by_key(|summary| std::cmp::Reverse(summary.updated_at));
            }
            Err(failure) => {
                sessions.failure = Some(failure.guidance(origin, None, now, false).message);
            }
        }
    }

    /// Whether the Sessions offered are still being read.
    pub fn is_reading_sessions(&self) -> bool {
        self.sessions
            .values()
            .any(|sessions| sessions.reading.is_some())
    }

    /// Why some Servers' Sessions are not offered.
    pub fn session_problems(&self) -> Vec<String> {
        self.sessions
            .values()
            .filter_map(|sessions| sessions.failure.clone())
            .collect()
    }

    /// The link sheet's rows: the Sessions linked first, then the rest, each
    /// the latest at work first, as the query narrows them.
    pub fn link_rows(&self) -> Vec<LinkRow> {
        let Some(IssuesSheet::Link(sheet)) = &self.sheet else {
            return Vec::new();
        };
        let query = sheet.query.trim().to_lowercase();
        let linked = self
            .sessions_linking(&sheet.at)
            .into_iter()
            // The first explicit link promotes a reference. Unlinking is
            // still available directly in the session's links sheet.
            .filter(|linked| linked.source != IssueLinkSource::Referenced)
            .map(|linked| linked.session)
            .collect::<Vec<_>>();
        let mut rows = self
            .sessions
            .iter()
            .flat_map(|(origin, sessions)| {
                sessions.sessions.iter().map(|summary| {
                    let session = SessionReference::new(origin.clone(), summary.session.id);
                    (
                        summary.updated_at,
                        LinkRow {
                            title: plain::one_line(&summary.title),
                            linked: linked.contains(&session),
                            changing: self.linking.contains_key(&session),
                            focused: false,
                            session,
                        },
                    )
                })
            })
            .filter(|(_, row)| row.title.to_lowercase().contains(&query))
            .collect::<Vec<_>>();
        rows.sort_by_key(|(updated, row)| (!row.linked, std::cmp::Reverse(*updated)));
        let mut rows = rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>();
        let focused = sheet.cursor.min(rows.len().saturating_sub(1));
        if let Some(row) = rows.get_mut(focused) {
            row.focused = true;
        }
        rows
    }

    /// Links the Session focused in the link sheet to the issue, or takes
    /// its link away.
    pub(super) fn toggle_link(&mut self) {
        let Some(IssuesSheet::Link(sheet)) = &self.sheet else {
            return;
        };
        let at = sheet.at.clone();
        if let Some(row) = self.link_rows().into_iter().find(|row| row.focused) {
            let result = if row.linked {
                self.unlink_from(at, &row.session)
            } else {
                self.link(at, &row.session)
            };
            if let Some(IssuesSheet::Link(sheet)) = &mut self.sheet {
                sheet.failure = result.err();
            }
        }
    }

    fn free_to_link(&self, session: &SessionReference) -> Result<(), String> {
        if self.linking.contains_key(session) {
            return Err(
                "Another change to that session's links isn't finished yet — try again once it is"
                    .to_owned(),
            );
        }
        Ok(())
    }

    fn link(&mut self, at: IssueAt, session: &SessionReference) -> Result<(), String> {
        self.free_to_link(session)?;
        let request = LinkSessionIssueRequest {
            link: self.link_request(&at),
            source: IssueLinkSource::Manual,
        };
        self.change_link(
            at,
            session,
            IssuesRequest::Link {
                session_id: session.session_id,
                request: Box::new(request),
            },
        );
        Ok(())
    }

    /// Takes the selected issue's link from `session`, or says why not now.
    pub fn unlink(&mut self, session: &SessionReference) -> Result<(), String> {
        let at = self
            .selected()
            .ok_or_else(|| "Select an issue first".to_owned())?;
        self.unlink_from(at, session)
    }

    fn unlink_from(&mut self, at: IssueAt, session: &SessionReference) -> Result<(), String> {
        self.free_to_link(session)?;
        let request = UnlinkSessionIssueRequest {
            issue: at.issue.clone(),
        };
        self.change_link(
            at,
            session,
            IssuesRequest::Unlink {
                session_id: session.session_id,
                request,
            },
        );
        Ok(())
    }

    /// Unlinks the Session focus stands on in the inspector, saying so where
    /// it cannot now.
    pub fn unlink_inspected(&mut self) {
        if let super::InspectorItem::Session(session) = self.inspected() {
            self.unlink_saying(&session);
        }
    }

    /// Takes the selected issue's link from `session`, saying so where it
    /// cannot now.
    pub fn unlink_saying(&mut self, session: &SessionReference) {
        if let Err(why) = self.unlink(session) {
            self.say(why, StatusRole::Warning);
        }
    }

    fn change_link(&mut self, at: IssueAt, session: &SessionReference, request: IssuesRequest) {
        self.notice = None;
        let id = self.ask(&session.origin, Pending::Link(at, session.clone()), request);
        self.linking.insert(session.clone(), id);
    }

    pub(super) fn take_link(
        &mut self,
        id: u64,
        at: &IssueAt,
        session: &SessionReference,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        if self.linking.get(session) == Some(&id) {
            self.linking.remove(session);
        }
        let title = self
            .sessions
            .get(&session.origin)
            .and_then(|sessions| {
                sessions
                    .sessions
                    .iter()
                    .find(|summary| summary.session.id == session.session_id)
            })
            .map(|summary| summary.title.clone());
        let through = self.asked;
        match answered!(result, Links) {
            Ok(links) => {
                let link = links
                    .links
                    .iter()
                    .find(|link| canonical(&link.issue) == canonical(&at.issue));
                if let Some(linked) = self
                    .details
                    .get_mut(at)
                    .map(|held| held.linked.entry(session.origin.clone()).or_default())
                {
                    linked.written_through = through;
                    let held = linked
                        .sessions
                        .iter()
                        .position(|linked| linked.session_id == session.session_id)
                        .map(|place| linked.sessions.remove(place));
                    if let Some(link) = link {
                        linked.sessions.push(IssueLinkedSession {
                            session_id: session.session_id,
                            title: title
                                .or_else(|| held.map(|held| held.title))
                                .unwrap_or_default(),
                            source: link.source,
                            linked_at: link.linked_at,
                        });
                    }
                }
            }
            Err(failure) => {
                let guidance = failure.guidance(&session.origin, None, self.now(), false);
                let why = format!("Couldn't change the link: {}", guidance.message);
                if let Some(linked) = self
                    .details
                    .get_mut(at)
                    .and_then(|held| held.linked.get_mut(&session.origin))
                {
                    linked.written_through = through;
                    linked.make_stale();
                }
                match &mut self.sheet {
                    // Another issue's links are no concern of this one's.
                    Some(IssuesSheet::Link(sheet)) if sheet.at == *at => sheet.failure = Some(why),
                    _ => self.say(why, guidance.role),
                }
            }
        }
    }

    /// What links `at`, beside what is known of it.
    fn link_request(&self, at: &IssueAt) -> IssueLinkRequest {
        let summary = self.summary_of(at);
        IssueLinkRequest {
            issue: at.issue.clone(),
            display_key: summary.map(|summary| summary.display_key.clone()),
            title: summary.map(|summary| summary.title.clone()),
            url: summary
                .map(|summary| summary.url.clone())
                .filter(|url| !url.is_empty()),
        }
    }

    /// Leaves for a Landing ready to begin a Session from the selected issue:
    /// in the Workspace its scope plainly belongs to — the only one, or the
    /// only one it is primary to — and otherwise in one the reader chooses.
    pub fn start_session(&mut self) -> IssuesOutcome {
        let Some(at) = self.selected() else {
            return IssuesOutcome::Nothing;
        };
        let holding = self
            .servers
            .get(&at.origin)
            .map(|server| server.holding(&at.issue))
            .unwrap_or_default();
        let primary = holding
            .iter()
            .filter(|(_, primary)| *primary)
            .map(|(workspace, _)| *workspace)
            .collect::<Vec<_>>();
        let workspace = match (holding.as_slice(), primary.as_slice()) {
            ([(workspace, _)], _) => Some((*workspace).clone()),
            (_, [workspace]) => Some((*workspace).clone()),
            _ => None,
        };
        IssuesOutcome::StartSession(Box::new(StartFromIssue {
            link: self.link_request(&at),
            workspace,
            origin: at.origin,
        }))
    }
}
