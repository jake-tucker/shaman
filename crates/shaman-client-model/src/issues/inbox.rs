//! The inbox: what each Server lists, merged into one list with every issue
//! once; what could not be read and why; the search line; and the row
//! selected.

use std::collections::{BTreeMap, HashMap};

use shaman_protocol::{
    ISSUE_MENTIONS_AND_SORT_SINCE, IssueDetail, IssueErrorKind, IssueListError, IssueListRequest,
    IssueListSort, IssueListState, IssueRef, IssueScopes, IssueStateCategory, IssueSummary,
    Outlook, ResolvedIssueUrl, SessionTimestamp, Workspace, WorkspaceId,
};

use super::{
    Changed, InboxFilter, IssueAt, IssueFailure, IssuesBrowser, IssuesFocus, IssuesRequest,
    IssuesResponse, OriginScope, Pending, RESUME_EVERY_MS, asks, canonical, canonical_scope, plain,
};
use crate::{
    checkouts_and_paths::workspace_name,
    forge_guidance::{ErrorGuidance, Guidance, GuidancePresentation},
    status::StatusRole,
};

/// One Server's issues, as it last said.
#[derive(Clone, Debug, Default)]
pub(super) struct ServerIssues {
    pub(super) scopes: Option<IssueScopes>,
    pub(super) workspaces: Vec<Workspace>,
    /// The Workspace the Client stands in here, listed or not.
    pub(super) stood_in: Option<Workspace>,
    /// Which protocol a Remote speaks: this machine's Server's own is this
    /// Client's, and never asked.
    speaks: Speaks,
    listing: Listing,
    /// When a listing a rate limit held back was last read again of the
    /// browser's own accord.
    resumed: u64,
}

/// Which protocol a Server speaks, as far as is known.
#[derive(Clone, Debug, Default)]
enum Speaks {
    /// Nothing was asked: it is this machine's own.
    #[default]
    AsThisClientDoes,
    Asking(u64),
    Known(u32),
    /// It could not be asked, which the listing finds out and says for
    /// itself.
    Unknown,
}

#[derive(Clone, Debug, Default)]
struct Listing {
    /// What the entries answer, cursors aside: none where they are to be read
    /// again.
    request: Option<IssueListRequest>,
    entries: Vec<IssueSummary>,
    /// What the entries were last answered to, where they were: the same as
    /// `request` but while the listing is read again.
    answers: Option<IssueListRequest>,
    cursors: BTreeMap<String, String>,
    errors: Vec<IssueListError>,
    failure: Option<IssueFailure>,
    /// What kept the last further page from being read whole, which asking
    /// for it again puts right.
    more_errors: Vec<IssueListError>,
    more_failure: Option<IssueFailure>,
    reading: Option<u64>,
    reading_more: Option<u64>,
}

impl ServerIssues {
    /// Has the listing read again, what it holds shown meanwhile, unless it
    /// is being read already.
    pub(super) fn forget_request(&mut self) {
        if self.listing.reading.is_none() {
            self.listing.request = None;
        }
    }

    /// Lets go of what was being read, every answer to it lost: it is read
    /// again when next asked for.
    pub(super) fn forget_owed(&mut self) {
        self.listing.reading = None;
        self.listing.reading_more = None;
        self.listing.request = None;
        if matches!(self.speaks, Speaks::Asking(_)) {
            self.speaks = Speaks::Unknown;
        }
    }

    /// Shows `summary` where `at` is listed.
    pub(super) fn show(&mut self, at: &IssueAt, summary: &IssueSummary) {
        for entry in &mut self.listing.entries {
            if entry.issue.normalized() == at.issue {
                *entry = summary.clone();
            }
        }
    }

    /// The Workspaces whose Issue Scopes hold `issue`, those it is primary to
    /// first.
    pub(super) fn holding(&self, issue: &IssueRef) -> Vec<(&Workspace, bool)> {
        let scope = canonical_scope(&issue.scope_ref());
        let mut holding = self
            .scopes
            .iter()
            .flat_map(|scopes| &scopes.scopes)
            .filter(|entry| canonical_scope(&entry.scope) == scope)
            .filter_map(|entry| Some((self.workspace(&entry.workspace_id)?, entry.primary)))
            .collect::<Vec<_>>();
        holding.sort_by_key(|(_, primary)| !primary);
        holding
    }

    pub(super) fn workspace(&self, id: &WorkspaceId) -> Option<&Workspace> {
        self.workspaces
            .iter()
            .chain(&self.stood_in)
            .find(|workspace| workspace.id == *id)
    }

    pub(super) fn ask_what_it_speaks(&mut self, id: u64) {
        self.speaks = Speaks::Asking(id);
    }

    /// Whether it speaks a protocol older than the one whose listings find
    /// who is mentioned and read the newest first, which it would leave out
    /// and say nothing of.
    const fn is_behind(&self) -> bool {
        matches!(self.speaks, Speaks::Known(speaks) if speaks < ISSUE_MENTIONS_AND_SORT_SINCE)
    }

    /// When the rate limit holding the listing back runs out, where one is.
    fn resumes_at(&self) -> Option<SessionTimestamp> {
        let listing = &self.listing;
        listing
            .errors
            .iter()
            .filter_map(|error| match error.kind {
                IssueErrorKind::RateLimited { retry_at, .. } => retry_at,
                _ => None,
            })
            .chain(listing.failure.as_ref().and_then(IssueFailure::resumes_at))
            .min()
    }
}

/// One row of the inbox.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxRow {
    pub at: IssueAt,
    pub summary: IssueSummary,
    /// The Workspace it belongs to, by name, or its Issue Scope where none
    /// of its Server's does.
    pub place: String,
    pub selected: bool,
}

/// What stands where the inbox has no rows to show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InboxStanding {
    Reading,
    Rows,
    /// Every Server answered, and nothing matches; or there is nothing to
    /// match, as the words say.
    Empty(&'static str),
    /// Nothing could be read, the banners saying why.
    Blocked,
}

/// Why part of the inbox could not be read, said above what could.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssuesBanner {
    pub origin: Outlook,
    pub guidance: Guidance,
}

impl IssuesBrowser {
    /// Which Servers' issues are shown.
    pub fn scope(&self) -> &OriginScope {
        &self.scope
    }

    pub fn filter(&self) -> &InboxFilter {
        &self.filter
    }

    fn in_scope(&self) -> Vec<Outlook> {
        self.origins
            .iter()
            .filter(|origin| self.scope.includes(origin))
            .cloned()
            .collect()
    }

    /// Shows the issues of the next Server, or of every one.
    pub fn cycle_origin(&mut self) {
        self.set_origin_scope(self.scope.next(&self.origins));
    }

    pub fn set_origin_scope(&mut self, scope: OriginScope) {
        self.opening = None;
        if self.scope != scope {
            self.scope = scope;
            self.selected = None;
            self.read_what_is_shown();
        }
    }

    pub(super) fn set_filter(&mut self, filter: InboxFilter) {
        self.opening = None;
        if self.filter != filter {
            self.filter = filter;
            self.selected = None;
            self.read_what_is_shown();
        }
    }

    /// Asks every Server in scope for the listing the filter names, where it
    /// does not hold it and is not already asked.
    pub(super) fn read_listings(&mut self) {
        for origin in self.in_scope() {
            let wanted = self.filter.request(&origin);
            let server = self.servers.entry(origin.clone()).or_default();
            if server.listing.request.as_ref() == Some(&wanted) {
                continue;
            }
            // One that would pass the filter over in silence, and list
            // everyone's issues as though they were the viewer's, is asked
            // only once it is known to understand it.
            if wanted.filter.mentions.is_some() {
                if matches!(server.speaks, Speaks::Asking(_)) {
                    // What already answers it shows meanwhile.
                    if server.listing.answers.as_ref() != Some(&wanted) {
                        server.listing = Listing::default();
                    }
                    continue;
                }
                if server.is_behind() {
                    server.listing = Listing {
                        answers: Some(wanted.clone()),
                        request: Some(wanted),
                        ..Listing::default()
                    };
                    continue;
                }
            }
            let id = self.ask(
                &origin,
                Pending::Listing(origin.clone()),
                IssuesRequest::List(wanted.clone()),
            );
            let listing = &mut self
                .servers
                .get_mut(&origin)
                .expect("the server was just entered")
                .listing;
            // What another filter found is no answer to this one.
            if listing.answers.as_ref() != Some(&wanted) {
                *listing = Listing::default();
            }
            listing.cursors.clear();
            listing.reading_more = None;
            listing.reading = Some(id);
            listing.request = Some(wanted);
        }
    }

    /// Whether any Server in scope is yet to answer the listing shown.
    pub fn is_reading(&self) -> bool {
        self.in_scope()
            .iter()
            .filter_map(|origin| self.servers.get(origin))
            .any(|server| {
                server.listing.reading.is_some()
                    || server.listing.request.is_none()
                        && matches!(server.speaks, Speaks::Asking(_))
            })
    }

    pub(super) fn take_what_it_speaks(
        &mut self,
        id: u64,
        origin: &Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        if let Some(server) = self
            .servers
            .get_mut(origin)
            .filter(|server| matches!(server.speaks, Speaks::Asking(asking) if asking == id))
        {
            server.speaks = match answered!(result, Speaks) {
                Ok(Some(speaks)) => Speaks::Known(speaks),
                Ok(None) | Err(_) => Speaks::Unknown,
            };
        }
    }

    /// What `origin` cannot do of the filter shown for being older than this
    /// machine, and which side updating puts it right.
    fn behind_guidance(&self, origin: &Outlook, server: &ServerIssues) -> Option<Guidance> {
        let remote = plain::one_line(origin.remote_name()?);
        let wire = &self.filter.wire;
        let warning = |message, presentation| Guidance {
            message,
            role: StatusRole::Warning,
            presentation,
            action: None,
            alternative: None,
            resumes_at: None,
            cached_cue: None,
        };
        let newest_first = wire.sort == IssueListSort::Created;
        // One that could not be asked what it speaks, and listed all the
        // same, may have passed the filter over.
        if matches!(server.speaks, Speaks::Unknown)
            && (wire.mentions.is_some() || newest_first)
            && server.listing.answers.is_some()
            && server.listing.failure.is_none()
        {
            return Some(warning(
                format!(
                    "Couldn't check that {remote} understands this filter, so what it lists may \
                     not match — refresh to check again"
                ),
                GuidancePresentation::Strip,
            ));
        }
        if !server.is_behind() {
            return None;
        }
        let (what, presentation) = if wire.mentions.is_some() {
            (
                "can't tell which issues mention you, so none of its are shown",
                GuidancePresentation::Blocking,
            )
        } else if newest_first {
            (
                "reads its recently updated issues first, so its newest may be missing",
                GuidancePresentation::Strip,
            )
        } else {
            return None;
        };
        Some(warning(
            format!("{remote} {what} — update Shaman on {remote}"),
            presentation,
        ))
    }

    /// Whether more issues may be read past those shown.
    pub fn offers_more(&self) -> bool {
        self.in_scope()
            .iter()
            .filter_map(|origin| self.servers.get(origin))
            .any(|server| !server.listing.cursors.is_empty())
    }

    /// Whether more are being read.
    pub fn is_reading_more(&self) -> bool {
        self.in_scope()
            .iter()
            .filter_map(|origin| self.servers.get(origin))
            .any(|server| server.listing.reading_more.is_some())
    }

    /// Reads the next page of every part with one, on every Server in scope.
    pub fn load_more(&mut self) {
        for origin in self.in_scope() {
            let Some(server) = self.servers.get(&origin) else {
                continue;
            };
            let listing = &server.listing;
            if listing.cursors.is_empty()
                || listing.reading.is_some()
                || listing.reading_more.is_some()
            {
                continue;
            }
            let request = IssueListRequest {
                cursors: listing.cursors.clone(),
                ..self.filter.request(&origin)
            };
            let id = self.ask(
                &origin,
                Pending::MoreListing(origin.clone()),
                IssuesRequest::List(request),
            );
            if let Some(server) = self.servers.get_mut(&origin) {
                server.listing.reading_more = Some(id);
            }
        }
    }

    pub(super) fn take_scopes(
        &mut self,
        origin: &Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        // A Server that cannot say its scopes cannot list them either, and
        // the listing says why.
        if let Ok(IssuesResponse::Scopes(scopes)) = result {
            self.servers.entry(origin.clone()).or_default().scopes = Some(scopes);
            self.settle_create_targets();
        }
    }

    pub(super) fn take_workspaces(
        &mut self,
        origin: &Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        if let Ok(IssuesResponse::Workspaces(workspaces)) = result {
            self.servers.entry(origin.clone()).or_default().workspaces = workspaces;
        }
    }

    /// `entries` as the changes made here leave them: where a read numbered
    /// `id` began before a change was answered, or its tracker's index is yet
    /// to catch up with one, the change stands. One changed out of what the
    /// filter shows is left out.
    fn as_changed(
        &self,
        id: u64,
        origin: &Outlook,
        entries: Vec<IssueSummary>,
    ) -> Vec<IssueSummary> {
        entries
            .into_iter()
            .filter_map(|mut entry| {
                plain::summary(&mut entry);
                let changed = self
                    .changed
                    .get(&IssueAt::new(origin.clone(), &entry.issue))
                    .filter(|changed| {
                        changed.through >= id || changed.summary.updated_at > entry.updated_at
                    });
                match changed {
                    Some(Changed { summary, .. }) => self
                        .shows_state(summary.state.category)
                        .then(|| summary.clone()),
                    None => Some(entry),
                }
            })
            .collect()
    }

    fn shows_state(&self, category: IssueStateCategory) -> bool {
        match self.filter.wire.state {
            IssueListState::Open => category != IssueStateCategory::Closed,
            IssueListState::Closed => category == IssueStateCategory::Closed,
            IssueListState::All | IssueListState::Unknown => true,
        }
    }

    /// The issues filed here on `origin` that its listing does not show and
    /// the filter plainly does: a search index takes a moment to learn of
    /// one.
    fn filed(&self, origin: &Outlook, listed: &[IssueSummary]) -> Vec<IssueSummary> {
        let wire = &self.filter.wire;
        if !wire.text.is_empty()
            || !wire.labels.is_empty()
            || wire.assignee.is_some()
            || wire.mentions.is_some()
            || self.filter.assignee().is_some()
            || !self.filter.hide_workspaces.is_empty()
        {
            return Vec::new();
        }
        self.changed
            .iter()
            .filter(|(at, changed)| {
                changed.filed
                    && at.origin == *origin
                    && self.shows_state(changed.summary.state.category)
                    && !listed
                        .iter()
                        .any(|entry| entry.issue.normalized() == at.issue)
            })
            .map(|(_, changed)| changed.summary.clone())
            .collect()
    }

    /// Lists an issue just filed, where the filter shows it.
    pub(super) fn list_filed(&mut self, at: &IssueAt) {
        let listed = self
            .servers
            .get(&at.origin)
            .map(|server| server.listing.entries.clone())
            .unwrap_or_default();
        let filed = self.filed(&at.origin, &listed);
        if let Some(server) = self.servers.get_mut(&at.origin) {
            server.listing.entries.extend(
                filed
                    .into_iter()
                    .filter(|entry| entry.issue.normalized() == at.issue),
            );
        }
    }

    pub(super) fn take_listing(
        &mut self,
        id: u64,
        origin: &Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let result = answered!(result, List);
        if self
            .servers
            .get(origin)
            .is_none_or(|server| server.listing.reading != Some(id))
        {
            return;
        }
        let result = result.map(|mut read| {
            read.errors.iter_mut().for_each(plain::list_error);
            read.entries = self.as_changed(id, origin, read.entries);
            let mut filed = self.filed(origin, &read.entries);
            filed.append(&mut read.entries);
            read.entries = filed;
            read
        });
        let listing = &mut self
            .servers
            .get_mut(origin)
            .expect("the server was just read")
            .listing;
        listing.reading = None;
        listing.answers.clone_from(&listing.request);
        match result {
            Ok(read) => {
                listing.entries = read.entries;
                listing.cursors = read.next_cursors;
                listing.errors = read.errors;
                listing.failure = None;
            }
            Err(failure) => {
                listing.errors.clear();
                listing.failure = Some(failure);
            }
        }
    }

    pub(super) fn take_more(
        &mut self,
        id: u64,
        origin: &Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let result = answered!(result, List);
        if self
            .servers
            .get(origin)
            .is_none_or(|server| server.listing.reading_more != Some(id))
        {
            return;
        }
        let result = result.map(|mut read| {
            read.errors.iter_mut().for_each(plain::list_error);
            read.entries = self.as_changed(id, origin, read.entries);
            read
        });
        let listing = &mut self
            .servers
            .get_mut(origin)
            .expect("the server was just read")
            .listing;
        let asked = std::mem::take(&mut listing.cursors);
        listing.reading_more = None;
        listing.more_errors.clear();
        listing.more_failure = None;
        match result {
            Ok(read) => {
                // Which part failed is not said, so where one did each goes
                // on from where it stood: reading one again only finds issues
                // already listed.
                listing.cursors = if read.errors.is_empty() {
                    BTreeMap::new()
                } else {
                    asked
                };
                listing
                    .cursors
                    .retain(|cursor, _| !read.settled_cursors.contains(cursor));
                listing.cursors.extend(read.next_cursors);
                for entry in read.entries {
                    let issue = entry.issue.normalized();
                    if !listing
                        .entries
                        .iter()
                        .any(|listed| listed.issue.normalized() == issue)
                    {
                        listing.entries.push(entry);
                    }
                }
                listing.more_errors = read.errors;
            }
            Err(failure) => {
                listing.cursors = asked;
                listing.more_failure = Some(failure);
            }
        }
    }

    /// Reads again each listing whose rate limit has run out.
    pub(super) fn resume(&mut self) {
        let mut resumed = false;
        for origin in self.in_scope() {
            let now = self.now;
            let Some(server) = self.servers.get_mut(&origin) else {
                continue;
            };
            if server.listing.reading.is_none()
                && server.resumes_at().is_some_and(|at| at.0 <= now)
                && now.saturating_sub(server.resumed) >= RESUME_EVERY_MS
            {
                server.resumed = now;
                server.forget_request();
                resumed = true;
            }
        }
        if resumed {
            self.read_listings();
        }
    }

    /// The entries every Server in scope lists, each issue once: as the
    /// Server that may change it reaches it, and this machine's before a
    /// Remote's, in the order the filter asks for.
    fn merged(&self) -> Vec<(IssueAt, &IssueSummary)> {
        let mut merged: Vec<(IssueAt, &IssueSummary)> = Vec::new();
        let mut placed: HashMap<IssueRef, usize> = HashMap::new();
        for origin in self.in_scope() {
            let Some(server) = self.servers.get(&origin) else {
                continue;
            };
            for entry in &server.listing.entries {
                let at = IssueAt::new(origin.clone(), &entry.issue);
                match placed.get(&canonical(&entry.issue)) {
                    Some(&place) => {
                        if entry.writable && !merged[place].1.writable {
                            merged[place] = (at, entry);
                        }
                    }
                    None => {
                        placed.insert(canonical(&entry.issue), merged.len());
                        merged.push((at, entry));
                    }
                }
            }
        }
        let newest = self.filter.wire.sort == IssueListSort::Created;
        merged.sort_by_key(|(at, entry)| {
            (
                std::cmp::Reverse(if newest {
                    entry.created_at
                } else {
                    entry.updated_at
                }),
                at.clone(),
            )
        });
        if let Some(search) = self.typed_words() {
            merged.retain(|(_, entry)| matches(entry, &search));
        }
        merged
    }

    /// The words being typed into the search, which narrow what is already
    /// listed until Enter searches the trackers for them.
    fn typed_words(&self) -> Option<Vec<String>> {
        let typed = self.search.as_deref()?;
        if plain::web_url(typed).is_some() {
            return None;
        }
        Some(
            typed
                .split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>(),
        )
    }

    /// The inbox's rows, in order.
    pub fn rows(&self) -> Vec<InboxRow> {
        let merged = self.merged();
        let selected = self.selected_among(&merged);
        merged
            .into_iter()
            .map(|(at, summary)| InboxRow {
                place: self.place_of(&at),
                selected: selected.as_ref() == Some(&at),
                at,
                summary: summary.clone(),
            })
            .collect()
    }

    /// The Workspace `at` belongs to on its Server, by name, or its scope.
    pub(super) fn place_of(&self, at: &IssueAt) -> String {
        self.servers
            .get(&at.origin)
            .and_then(|server| {
                server
                    .holding(&at.issue)
                    .first()
                    .map(|(workspace, _)| workspace_name(&workspace.path))
            })
            .unwrap_or_else(|| at.issue.scope.clone())
    }

    pub fn standing(&self) -> InboxStanding {
        if !self.merged().is_empty() {
            return InboxStanding::Rows;
        }
        if self.is_reading() {
            return InboxStanding::Reading;
        }
        if !self.banners().is_empty() {
            return InboxStanding::Blocked;
        }
        let scopeless = self.in_scope().iter().all(|origin| {
            self.servers
                .get(origin)
                .and_then(|server| server.scopes.as_ref())
                .is_some_and(|scopes| scopes.scopes.is_empty())
        });
        InboxStanding::Empty(if scopeless {
            "None of your workspaces has a repository whose issues can be read here"
        } else {
            "No issues match"
        })
    }

    /// What could not be read and why, each reason once.
    pub fn banners(&self) -> Vec<IssuesBanner> {
        let now = self.now();
        let mut banners: Vec<IssuesBanner> = Vec::new();
        for origin in self.in_scope() {
            let Some(server) = self.servers.get(&origin) else {
                continue;
            };
            let listing = &server.listing;
            let cached = !listing.entries.is_empty();
            let errors = listing
                .errors
                .iter()
                .chain(&listing.more_errors)
                .map(|error| {
                    let mut guidance = error.kind.guidance(
                        &asks::context(&origin, Some(&error.host), now)
                            .with_cached(cached)
                            .with_said(&error.message),
                    );
                    // What is wrong with one repository alone names it.
                    if let [scope] = error.scopes.as_slice()
                        && matches!(
                            error.kind,
                            IssueErrorKind::NotFound | IssueErrorKind::Forbidden
                        )
                    {
                        guidance.message =
                            format!("{}: {}", plain::one_line(scope), guidance.message);
                    }
                    guidance
                });
            let failure = listing
                .failure
                .iter()
                .chain(&listing.more_failure)
                .map(|failure| failure.guidance(&origin, None, now, cached));
            let behind = self.behind_guidance(&origin, server);
            for guidance in behind.into_iter().chain(errors).chain(failure) {
                if !banners
                    .iter()
                    .any(|banner| banner.guidance.message == guidance.message)
                {
                    banners.push(IssuesBanner {
                        origin: origin.clone(),
                        guidance,
                    });
                }
            }
        }
        banners
    }

    /// The issue selected: the one the reader chose, while it is listed or
    /// held whole, and otherwise the first listed.
    pub fn selected(&self) -> Option<IssueAt> {
        self.selected_among(&self.merged())
    }

    fn selected_among(&self, merged: &[(IssueAt, &IssueSummary)]) -> Option<IssueAt> {
        self.selected
            .as_ref()
            .filter(|selected| {
                self.details.contains_key(selected) || merged.iter().any(|(at, _)| at == *selected)
            })
            .cloned()
            .or_else(|| merged.first().map(|(at, _)| at.clone()))
    }

    /// What is known of `at` short of reading it whole.
    pub(super) fn summary_of(&self, at: &IssueAt) -> Option<&IssueSummary> {
        self.details
            .get(at)
            .and_then(|held| held.detail())
            .map(|detail: &IssueDetail| &detail.summary)
            .or_else(|| {
                self.servers.get(&at.origin).and_then(|server| {
                    server
                        .listing
                        .entries
                        .iter()
                        .find(|entry| entry.issue.normalized() == at.issue)
                })
            })
    }

    pub fn select_next(&mut self) {
        self.move_selection(1);
    }

    pub fn select_previous(&mut self) {
        self.move_selection(-1);
    }

    fn move_selection(&mut self, by: isize) {
        let merged = self.merged();
        let Some(last) = merged.len().checked_sub(1) else {
            return;
        };
        let at = self
            .selected_among(&merged)
            .and_then(|selected| merged.iter().position(|(at, _)| *at == selected));
        let next = at.map_or(0, |at| at.saturating_add_signed(by).min(last));
        let next = merged[next].0.clone();
        self.select(&next);
    }

    /// Selects `at`, where it is listed.
    pub fn select(&mut self, at: &IssueAt) {
        self.opening = None;
        if self.selected.as_ref() != Some(at)
            && self.merged().iter().any(|(listed, _)| listed == at)
        {
            self.selected = Some(at.clone());
            self.notice = None;
            self.inspected = super::InspectorItem::default();
            self.read_what_is_shown();
        }
    }

    /// Steps into the issue selected.
    pub fn open_selected(&mut self) {
        if self.selected().is_some() {
            self.set_focus(IssuesFocus::Reader);
        }
    }

    /// The words the search line holds: those being typed, or those searched
    /// for.
    pub fn search(&self) -> &str {
        self.search.as_deref().unwrap_or(&self.filter.wire.text)
    }

    /// Whether the search is being typed.
    pub fn is_searching(&self) -> bool {
        self.search.is_some()
    }

    /// Begins typing the search, from the words last searched for.
    pub fn begin_search(&mut self) {
        self.set_focus(IssuesFocus::Inbox);
        self.search = Some(self.filter.wire.text.clone());
    }

    pub(super) fn set_search(&mut self, text: String) {
        if let Some(search) = &mut self.search {
            *search = text;
        }
    }

    /// Searches the trackers for the words typed, or opens the issue whose
    /// address was.
    pub fn confirm_search(&mut self) {
        let Some(typed) = self.search.take() else {
            return;
        };
        let typed = typed.trim().to_owned();
        if let Some(url) = plain::web_url(&typed) {
            let origin = self.server_recognising(url);
            let id = self.ask(
                &origin,
                Pending::Url(origin.clone()),
                IssuesRequest::ResolveUrl(url.to_owned()),
            );
            self.opening = Some(id);
            self.say("Opening the issue…", StatusRole::Info);
            return;
        }
        let mut filter = self.filter.clone();
        filter.wire.text = typed;
        self.set_filter(filter);
    }

    /// Stops searching, and shows what the filter does without it, answering
    /// whether anything was searched for.
    pub fn clear_search(&mut self) -> bool {
        let typing = self.search.take().is_some();
        let mut filter = self.filter.clone();
        filter.wire.text.clear();
        let searched = filter != self.filter;
        self.set_filter(filter);
        typing || searched
    }

    /// The Server to ask which issue `url` names: the first with a tracker
    /// on its host, and this machine's where none is known to have one.
    fn server_recognising(&self, url: &str) -> Outlook {
        let host = url
            .split_once("://")
            .map_or(url, |(_, rest)| rest)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        self.origins
            .iter()
            .find(|origin| {
                self.servers
                    .get(origin)
                    .and_then(|server| server.scopes.as_ref())
                    .is_some_and(|scopes| {
                        scopes
                            .url_patterns
                            .iter()
                            .any(|pattern| pattern.host.eq_ignore_ascii_case(&host))
                    })
            })
            .cloned()
            .unwrap_or_default()
    }

    /// Turns the reader to the issue `at`, listed or not, as a link to it from
    /// outside the browser does.
    pub fn show_issue(&mut self, at: IssueAt) {
        self.turn_to(at);
        self.read_what_is_shown();
    }

    fn turn_to(&mut self, at: IssueAt) {
        self.details.entry(at.clone()).or_default();
        self.selected = Some(at);
        self.notice = None;
        self.inspected = super::InspectorItem::default();
        self.set_focus(IssuesFocus::Reader);
    }

    pub(super) fn take_url(
        &mut self,
        id: u64,
        origin: Outlook,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        // A reader who has turned to anything else since is left there.
        if self.opening.take_if(|opening| *opening == id).is_none() || self.sheet.is_some() {
            return;
        }
        let resolved = answered!(result, ResolvedUrl);
        match resolved {
            Ok(ResolvedIssueUrl { issue, .. }) => {
                self.turn_to(IssueAt::new(origin, &issue));
            }
            Err(failure) => {
                let guidance = failure.guidance(&origin, None, self.now(), false);
                self.say(guidance.message, guidance.role);
            }
        }
    }
}

/// Whether `entry` says every one of `words`, however they are cased.
fn matches(entry: &IssueSummary, words: &[String]) -> bool {
    let said = std::iter::once(entry.title.as_str())
        .chain([entry.display_key.as_str(), entry.issue.scope.as_str()])
        .chain(entry.labels.iter().map(|label| label.name.as_str()))
        .chain(entry.author.iter().map(|author| author.login.as_str()))
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    words
        .iter()
        .all(|word| said.iter().any(|said| said.contains(word)))
}
