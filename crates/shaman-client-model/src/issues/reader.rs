//! The issue selected: read whole, with its older comments and what happened
//! to it; what may be done with it and why the rest may not; and the changes
//! made to it, one at a time.

use std::collections::BTreeMap;

use shaman_protocol::{
    IssueComment, IssueCommentsRequest, IssueDetail, IssueDetailRequest, IssueErrorKind,
    IssueEvent, IssueEventKind, IssueLinkedPullRequest, IssueReactionKind, IssueSummary, Outlook,
    PullRequestRef, SessionReference, SessionTimestamp, UpdateIssueRequest,
};

use super::{
    DETAILS_AT_ONCE, DETAILS_KEPT, IssueAt, IssueFailure, IssuesBrowser, IssuesOutcome,
    IssuesRequest, IssuesResponse, IssuesSheet, Pending, REREAD_AFTER_MS, RESUME_EVERY_MS, asks,
    linking::LinkedSessions, plain,
};
use crate::{
    forge_guidance::{ErrorGuidance, Guidance, MutationGuard},
    status::StatusRole,
};

/// An issue held whole, and what is being read of it.
#[derive(Clone, Debug)]
pub(super) struct HeldIssue {
    detail: Option<IssueDetail>,
    /// The read of it under way.
    reading: Option<u64>,
    /// Whether it is to be read again: nothing read of it yet, or something
    /// changed since that only a read can tell.
    stale: bool,
    /// When it was last read, which tells the latest turned to from the rest.
    read_at: u64,
    failure: Option<IssueFailure>,
    /// When it was last read again of the browser's own accord.
    resumed: u64,
    /// The last ask made when a change to it was answered: a read numbered no
    /// higher may have been made before the change.
    written_through: u64,
    older: Option<u64>,
    older_failure: Option<IssueFailure>,
    /// The Sessions linking it, by the Server each lives on.
    pub(super) linked: BTreeMap<Outlook, LinkedSessions>,
}

impl Default for HeldIssue {
    fn default() -> Self {
        Self {
            detail: None,
            reading: None,
            stale: true,
            read_at: 0,
            failure: None,
            resumed: 0,
            written_through: 0,
            older: None,
            older_failure: None,
            linked: BTreeMap::new(),
        }
    }
}

impl HeldIssue {
    pub(super) fn detail(&self) -> Option<&IssueDetail> {
        self.detail.as_ref()
    }

    pub(super) fn make_stale(&mut self) {
        self.stale = true;
        for linked in self.linked.values_mut() {
            linked.make_stale();
        }
    }

    /// Lets go of what was being read, every answer to it lost, to be read
    /// again when next shown.
    pub(super) fn forget_owed(&mut self) {
        self.reading = None;
        self.older = None;
        for linked in self.linked.values_mut() {
            linked.forget_owed();
        }
        self.make_stale();
    }

    /// Holds `detail`, newly read, keeping the older comments already read
    /// ahead of its own.
    fn hold(&mut self, mut detail: IssueDetail, now: u64) {
        if let Some(held) = self.detail.take()
            && let Some(first) = detail.comments.first()
            && let Some(place) = held
                .comments
                .iter()
                .position(|comment| comment.id == first.id)
            && place > 0
        {
            let mut comments = held.comments;
            comments.truncate(place);
            comments.append(&mut detail.comments);
            detail.comments = comments;
            detail.comments_cursor = held.comments_cursor;
        }
        self.detail = Some(detail);
        self.read_at = now;
        self.failure = None;
    }

    /// Takes `detail` as a change answered it, `through` being the last ask
    /// made by now.
    pub(super) fn take_written(&mut self, mut detail: IssueDetail, now: u64, through: u64) {
        self.written_through = through;
        self.stale = false;
        if let Some(held) = &self.detail {
            // A change that stands but could not be read back answers the
            // issue without its thread, which is kept and read again.
            let unread = detail.comments.is_empty() && !held.comments.is_empty()
                || detail.timeline.is_empty() && !held.timeline.is_empty();
            if unread {
                detail.comments.clone_from(&held.comments);
                detail.comments_cursor.clone_from(&held.comments_cursor);
                detail.timeline.clone_from(&held.timeline);
                self.stale = true;
            }
        }
        self.hold(detail, now);
    }
}

/// One change to an issue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssueChange {
    Edit,
    State,
    Labels,
    Assignees,
    Comment,
    /// A reaction, to one of its comments where one is named.
    Reaction(Option<String>),
}

impl IssueChange {
    /// What is said while it is under way.
    pub const fn doing(&self) -> &'static str {
        match self {
            Self::Edit => "Saving the edit…",
            Self::State => "Changing the state…",
            Self::Labels => "Changing the labels…",
            Self::Assignees => "Changing the assignees…",
            Self::Comment => "Adding the comment…",
            Self::Reaction(_) => "Changing the reaction…",
        }
    }

    const fn failed(&self) -> &'static str {
        match self {
            Self::Edit => "Couldn't save the edit",
            Self::State => "Couldn't change the state",
            Self::Labels => "Couldn't change the labels",
            Self::Assignees => "Couldn't change the assignees",
            Self::Comment => "Couldn't add the comment",
            Self::Reaction(_) => "Couldn't change the reaction",
        }
    }

    const fn done(&self) -> &'static str {
        match self {
            Self::Edit => "Saved the edit",
            Self::State => "Changed the state",
            Self::Labels => "Changed the labels",
            Self::Assignees => "Changed the assignees",
            Self::Comment => "Added the comment",
            Self::Reaction(_) => "Changed the reaction",
        }
    }

    /// What is offered for it by the tracker and allowed the viewer.
    fn allowed(&self, detail: &IssueDetail) -> (bool, bool) {
        let offers = &detail.capabilities;
        let may = &detail.viewer_permissions;
        match self {
            Self::Edit => (true, may.can_edit),
            Self::State => (!detail.states.is_empty(), may.can_set_state),
            Self::Labels => (offers.labels, may.can_label),
            Self::Assignees => (offers.assignees, may.can_assign),
            Self::Comment => (offers.comments, may.can_comment),
            Self::Reaction(_) => (offers.reactions, may.can_react),
        }
    }

    const fn what(&self) -> &'static str {
        match self {
            Self::Edit => "edit this issue",
            Self::State => "change this issue's state",
            Self::Labels => "label this issue",
            Self::Assignees => "assign this issue",
            Self::Comment => "comment on this issue",
            Self::Reaction(_) => "react to this issue",
        }
    }
}

/// What focus stands on in the inspector, or may.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum InspectorItem {
    #[default]
    Start,
    Link,
    State,
    Labels,
    Assignees,
    /// A pull request the issue names, by its address.
    PullRequest(String),
    Session(SessionReference),
    /// Its page on its tracker.
    Open,
}

/// How the issue's reading stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IssueStanding {
    /// Nothing but its summary is held, and it is being read whole.
    Reading,
    /// It is held whole.
    Whole,
    /// It could not be read whole.
    Unread,
}

/// The issue selected, as the reader and the inspector show it.
#[derive(Clone, Debug)]
pub struct IssueReading<'a> {
    pub at: IssueAt,
    /// What the inbox knows of it, or its detail does: none for one opened by
    /// its address and not yet read.
    pub summary: Option<&'a IssueSummary>,
    pub detail: Option<&'a IssueDetail>,
    pub standing: IssueStanding,
    /// Why it could not be read, or read again.
    pub problem: Option<Box<Guidance>>,
    /// The badge it wears where it may be read and not changed.
    pub badge: Option<&'static str>,
    /// The change to it under way.
    pub changing: Option<&'a IssueChange>,
    /// Whether the comments before those shown are being read.
    pub reading_older: bool,
    pub older_problem: Option<String>,
}

/// One entry of an issue's thread, in the order it happened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ThreadItem<'a> {
    Comment(&'a IssueComment),
    Event(&'a IssueEvent),
}

/// Where an entry of an issue's thread stands in what was read of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadPlace {
    Comment(usize),
    Event(usize),
}

impl ThreadPlace {
    /// The entry, where `detail` still holds it.
    pub fn of(self, detail: &IssueDetail) -> Option<ThreadItem<'_>> {
        match self {
            Self::Comment(at) => detail.comments.get(at).map(ThreadItem::Comment),
            Self::Event(at) => detail.timeline.get(at).map(ThreadItem::Event),
        }
    }
}

impl ThreadItem<'_> {
    fn at(&self) -> SessionTimestamp {
        match self {
            Self::Comment(comment) => comment.created_at,
            Self::Event(event) => event.at,
        }
    }
}

impl IssuesBrowser {
    /// Reads the issue selected whole, and the Sessions linking it, where
    /// they are not held or not lately read. Passing over issues quickly
    /// reads only a few of them: the one stopped on is read as another is
    /// answered.
    pub(super) fn read_selected(&mut self) {
        let Some(at) = self.selected() else {
            return;
        };
        let under_way = self
            .details
            .values()
            .filter(|held| held.reading.is_some())
            .count();
        let held = self.details.entry(at.clone()).or_default();
        let lapsed = held.failure.is_none()
            && held.detail.is_some()
            && self.now.saturating_sub(held.read_at) >= REREAD_AFTER_MS
            && self.turned_to.as_ref() != Some(&at);
        self.turned_to = Some(at.clone());
        if lapsed {
            held.make_stale();
        }
        if held.reading.is_none() && held.stale && under_way < DETAILS_AT_ONCE {
            held.stale = false;
            let request = IssueDetailRequest {
                relationship_cursors: None,
                issue: at.issue.clone(),
                include_timeline: true,
            };
            let id = self.ask(
                &at.origin,
                Pending::Detail(at.clone()),
                IssuesRequest::Detail(request),
            );
            if let Some(held) = self.details.get_mut(&at) {
                held.reading = Some(id);
            }
        }
        // One only passed over is not asked of either.
        if self
            .details
            .get(&at)
            .is_some_and(|held| held.reading.is_some() || held.detail.is_some())
        {
            self.read_linked(&at);
        }
        self.forget_details(&at);
    }

    /// Reads the issue selected again once the rate limit that kept it from
    /// being read has run out.
    pub(super) fn resume_selected(&mut self) {
        let now = self.now;
        let Some(held) = self
            .selected()
            .and_then(|at| self.details.get_mut(&at))
            .filter(|held| held.reading.is_none() && !held.stale)
        else {
            return;
        };
        let ran_out = held
            .failure
            .as_ref()
            .and_then(IssueFailure::resumes_at)
            .is_some_and(|at| at.0 <= now);
        if ran_out && now.saturating_sub(held.resumed) >= RESUME_EVERY_MS {
            held.resumed = now;
            held.stale = true;
            self.read_selected();
        }
    }

    /// Lets go of the issues longest since read, past those kept.
    fn forget_details(&mut self, selected: &IssueAt) {
        while self.details.len() > DETAILS_KEPT {
            let Some(oldest) = self
                .details
                .iter()
                .filter(|(at, held)| {
                    *at != selected && held.reading.is_none() && !self.changing.contains_key(at)
                })
                .min_by_key(|(_, held)| held.read_at)
                .map(|(at, _)| at.clone())
            else {
                return;
            };
            self.details.remove(&oldest);
        }
    }

    pub(super) fn take_detail(
        &mut self,
        id: u64,
        at: &IssueAt,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let now = self.now;
        let Some(held) = self.details.get_mut(at) else {
            return;
        };
        if held.reading != Some(id) {
            return;
        }
        held.reading = None;
        let result = answered!(result, Detail);
        // One begun before a change was answered may have been made before
        // the change: it is asked again, and what the change answered stands.
        if held.written_through >= id {
            held.stale = true;
            return;
        }
        match result {
            Ok(mut detail) => {
                plain::detail(&mut detail);
                let named = detail
                    .linked_pull_requests
                    .iter()
                    .filter_map(|named| PullRequestRef::of_page(&named.url))
                    .collect::<Vec<_>>();
                if !named.is_empty() {
                    self.pull_requests_read.push((at.origin.clone(), named));
                }
                held.hold(*detail, now);
                let summary = held
                    .detail()
                    .map(|detail| detail.summary.clone())
                    .expect("the detail was just held");
                if let Some(server) = self.servers.get_mut(&at.origin) {
                    server.show(at, &summary);
                }
            }
            Err(failure) => held.failure = Some(failure),
        }
    }

    /// The issue selected, where one is.
    pub fn reading(&self) -> Option<IssueReading<'_>> {
        let at = self.selected()?;
        let held = self.details.get(&at);
        let detail = held.and_then(HeldIssue::detail);
        let summary = self.summary_of(&at);
        let failure = held.and_then(|held| held.failure.as_ref());
        let standing = if detail.is_some() {
            IssueStanding::Whole
        } else if failure.is_some() && held.is_some_and(|held| held.reading.is_none()) {
            IssueStanding::Unread
        } else {
            IssueStanding::Reading
        };
        Some(IssueReading {
            problem: failure
                .filter(|_| standing != IssueStanding::Reading)
                .map(|failure| {
                    Box::new(failure.guidance(
                        &at.origin,
                        Some(&at.issue.host),
                        self.now(),
                        detail.is_some(),
                    ))
                }),
            badge: summary
                .filter(|summary| !summary.writable)
                .and_then(|_| MutationGuard::ReadOnly.badge()),
            changing: self.changing.get(&at).map(|(_, change)| change),
            reading_older: held.is_some_and(|held| held.older.is_some()),
            older_problem: held
                .and_then(|held| held.older_failure.as_ref())
                .map(|failure| {
                    failure
                        .guidance(&at.origin, Some(&at.issue.host), self.now(), false)
                        .message
                }),
            summary,
            detail,
            standing,
            at,
        })
    }

    /// Whether what happened to the issue is shown among its comments.
    pub fn shows_timeline(&self) -> bool {
        !self.timeline_hidden
    }

    pub fn toggle_timeline(&mut self) {
        self.timeline_hidden = !self.timeline_hidden;
    }

    /// The selected issue's comments, and what happened to it where that is
    /// shown, in the order each came.
    pub fn thread(&self) -> Vec<ThreadItem<'_>> {
        let Some(detail) = self.selected().and_then(|at| self.detail_of(&at)) else {
            return Vec::new();
        };
        self.thread_places(detail)
            .into_iter()
            .filter_map(|place| place.of(detail))
            .collect()
    }

    /// What is held of `at`, where it was read whole.
    pub fn detail_of(&self, at: &IssueAt) -> Option<&IssueDetail> {
        self.details.get(at).and_then(HeldIssue::detail)
    }

    /// Where each entry of `detail`'s thread stands in it, in the order each
    /// came, for a Client drawing only those in view.
    pub fn thread_places(&self, detail: &IssueDetail) -> Vec<ThreadPlace> {
        let mut places = (0..detail.comments.len())
            .map(ThreadPlace::Comment)
            .collect::<Vec<_>>();
        if self.shows_timeline() {
            places.extend((0..detail.timeline.len()).map(ThreadPlace::Event));
        }
        places.sort_by_key(|place| place.of(detail).map(|item| item.at()));
        places
    }

    /// Reads the comments before those shown.
    pub fn load_older_comments(&mut self) {
        let Some(at) = self.selected() else {
            return;
        };
        let Some(cursor) = self
            .details
            .get(&at)
            .filter(|held| held.older.is_none())
            .and_then(HeldIssue::detail)
            .and_then(|detail| detail.comments_cursor.clone())
        else {
            return;
        };
        let id = self.ask(
            &at.origin,
            Pending::OlderComments(at.clone()),
            IssuesRequest::OlderComments(IssueCommentsRequest {
                issue: at.issue.clone(),
                cursor: Some(cursor),
            }),
        );
        if let Some(held) = self.details.get_mut(&at) {
            held.older = Some(id);
            held.older_failure = None;
        }
    }

    pub(super) fn take_older_comments(
        &mut self,
        id: u64,
        at: &IssueAt,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let Some(held) = self.details.get_mut(at) else {
            return;
        };
        if held.older != Some(id) {
            return;
        }
        held.older = None;
        let result = answered!(result, OlderComments);
        match (result, &mut held.detail) {
            (Ok(mut page), Some(detail)) => {
                page.comments.iter_mut().for_each(plain::comment);
                page.comments
                    .retain(|older| !detail.comments.iter().any(|held| held.id == older.id));
                page.comments.append(&mut detail.comments);
                detail.comments = page.comments;
                detail.comments_cursor = page.cursor;
            }
            (Err(failure), _) => held.older_failure = Some(failure),
            (Ok(_), None) => {}
        }
    }

    /// Why `change` may not be made to the issue selected, where it may not:
    /// what a control withheld says, and a key refused.
    pub fn withheld(&self, change: &IssueChange) -> Option<String> {
        let Some(at) = self.selected() else {
            return Some("Select an issue first".to_owned());
        };
        if self
            .summary_of(&at)
            .is_some_and(|summary| !summary.writable)
        {
            return Some(
                MutationGuard::ReadOnly
                    .guidance(&asks::context(&at.origin, Some(&at.issue.host), self.now()))
                    .message,
            );
        }
        let Some(detail) = self.details.get(&at).and_then(HeldIssue::detail) else {
            return Some("This issue isn't read yet — try again once it is".to_owned());
        };
        let (offered, allowed) = change.allowed(detail);
        if !offered {
            return Some(format!(
                "This issue's tracker has no way to {}",
                change.what()
            ));
        }
        (!allowed).then(|| {
            let place = at
                .origin
                .remote_name()
                .map_or_else(|| "on this machine".to_owned(), |name| format!("on {name}"));
            format!("The account signed in {place} may not {}", change.what())
        })
    }

    /// Why a change to `at` must wait, where one under way has it: another
    /// made now would be judged against what that one is changing.
    pub(super) fn busy(&self, at: &IssueAt) -> Option<String> {
        self.changing.get(at).map(|_| {
            format!(
                "Another change to {} isn't finished yet — try again once it is",
                self.called(at)
            )
        })
    }

    /// What `at` is called, as its tracker writes it: "#12".
    fn called(&self, at: &IssueAt) -> String {
        self.summary_of(at).map_or_else(
            || plain::one_line(&at.issue.key),
            |summary| summary.display_key.clone(),
        )
    }

    /// Asks for `change` to `at`, as `request` makes it, or says why not now.
    pub(super) fn change(
        &mut self,
        at: &IssueAt,
        change: IssueChange,
        request: IssuesRequest,
    ) -> Result<u64, String> {
        if let Some(busy) = self.busy(at) {
            return Err(busy);
        }
        self.notice = None;
        let id = self.ask(
            &at.origin,
            Pending::Change(at.clone(), change.clone()),
            request,
        );
        self.changing.insert(at.clone(), (id, change));
        Ok(id)
    }

    /// A change to `at`'s title, body, labels or assignees, changing none of
    /// them yet.
    pub(super) fn update_of(at: &IssueAt) -> UpdateIssueRequest {
        UpdateIssueRequest {
            issue: at.issue.clone(),
            title: None,
            body: None,
            labels: None,
            assignees: None,
            relationships: None,
        }
    }

    pub(super) fn take_change(
        &mut self,
        id: u64,
        at: &IssueAt,
        change: IssueChange,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        if self
            .changing
            .get(at)
            .is_some_and(|(under_way, _)| *under_way == id)
        {
            self.changing.remove(at);
        }
        match result {
            Ok(IssuesResponse::Detail(detail)) => self.take_changed(at, *detail, false),
            Ok(IssuesResponse::Comment(comment)) => self.take_comment(at, *comment),
            Ok(IssuesResponse::Reactions(reactions)) => {
                let through = self.asked;
                if let Some(held) = self.details.get_mut(at) {
                    held.written_through = through;
                    if let Some(detail) = &mut held.detail {
                        match &change {
                            IssueChange::Reaction(Some(comment)) => {
                                if let Some(comment) =
                                    detail.comments.iter_mut().find(|held| held.id == *comment)
                                {
                                    comment.reactions = reactions.reactions;
                                }
                            }
                            _ => detail.reactions = reactions.reactions,
                        }
                    }
                }
            }
            Ok(_) => {
                self.fail_change(
                    id,
                    at,
                    &change,
                    &IssueFailure::new(None, "the server answered something else"),
                );
                return;
            }
            Err(failure) => {
                self.fail_change(id, at, &change, &failure);
                return;
            }
        }
        self.sent.remove(&id);
        if self.sheet.as_ref().is_some_and(|sheet| sheet.awaits(id)) {
            self.sheet = None;
        }
        // A reaction shows for itself.
        if !matches!(change, IssueChange::Reaction(_)) {
            self.say(change.done(), StatusRole::Success);
        }
    }

    fn take_comment(&mut self, at: &IssueAt, mut comment: IssueComment) {
        plain::comment(&mut comment);
        let through = self.asked;
        let Some(held) = self.details.get_mut(at) else {
            return;
        };
        held.written_through = through;
        let Some(detail) = &mut held.detail else {
            return;
        };
        if !detail.comments.iter().any(|held| held.id == comment.id) {
            detail.summary.comment_count += 1;
            detail.summary.updated_at = detail.summary.updated_at.max(comment.created_at);
            detail.comments.push(comment);
        }
        let summary = detail.summary.clone();
        self.remember_change(at, summary, false);
    }

    /// Says why `change` was not made where it was asked for: in the sheet
    /// that asked, or once aloud. A change refused or lost may have been made
    /// all the same, in whole or in part, so the issue is read again.
    fn fail_change(&mut self, id: u64, at: &IssueAt, change: &IssueChange, failure: &IssueFailure) {
        let guidance = failure.guidance(&at.origin, Some(&at.issue.host), self.now(), false);
        let through = self.asked;
        if let Some(held) = self.details.get_mut(at) {
            held.written_through = through;
            held.stale = true;
            // What was writable is so no longer, and its controls go.
            if failure.kind == Some(IssueErrorKind::ReadOnly)
                && let Some(detail) = &mut held.detail
            {
                detail.summary.writable = false;
            }
        }
        let why = format!("{}: {}", change.failed(), guidance.message);
        match &mut self.sheet {
            Some(sheet) if sheet.awaits(id) => {
                if let (
                    Some(IssueErrorKind::AmbiguousTransition { candidates }),
                    IssuesSheet::State(state),
                ) = (&failure.kind, &mut *sheet)
                {
                    state.narrow_to(candidates);
                }
                sheet.fail(why);
            }
            _ => self.give_back(id, why, guidance.role),
        }
    }

    /// Says `why` what the ask numbered `id` asked was not done, its sheet
    /// closed since. What was typed in it is kept for when the reader next
    /// comes to write the same, rather than opened over whatever now has
    /// their keys.
    pub(super) fn give_back(&mut self, id: u64, why: String, role: StatusRole) {
        let Some(mut sheet) = self.sent.remove(&id) else {
            self.say(why, role);
            return;
        };
        let named = sheet.at().map(|at| self.called(at)).unwrap_or_default();
        let sendable = sheet
            .at()
            .is_none_or(|at| self.summary_of(at).is_none_or(|summary| summary.writable));
        let kept = match (&sheet, sendable) {
            (IssuesSheet::Comment(_), true) => {
                format!("What you wrote is kept — comment on {named} again to go on with it")
            }
            (IssuesSheet::Comment(_), false) => {
                format!("What you wrote is kept — comment on {named} again to copy it")
            }
            (IssuesSheet::Edit(_), true) => {
                format!("What you wrote is kept — edit {named} again to go on with it")
            }
            (IssuesSheet::Edit(_), false) => {
                format!("What you wrote is kept — edit {named} again to copy it")
            }
            _ => "What you wrote is kept — begin a new issue to go on with it".to_owned(),
        };
        sheet.fail(why.clone());
        self.given_back.retain(|held| !held.is_for_the_same(&sheet));
        self.given_back.push(sheet);
        self.say(format!("{why}. {kept}"), role);
    }

    /// The page the selected issue has on its tracker.
    pub fn open_on_tracker(&self) -> IssuesOutcome {
        self.selected()
            .and_then(|at| {
                self.summary_of(&at)
                    .and_then(|summary| plain::web_url(&summary.url))
                    .map(str::to_owned)
            })
            .map_or(IssuesOutcome::Nothing, IssuesOutcome::OpenLink)
    }

    /// The inspector's items, in order.
    pub fn inspector_items(&self) -> Vec<InspectorItem> {
        let mut items = vec![InspectorItem::Start, InspectorItem::Link];
        items.extend(
            [
                (InspectorItem::State, IssueChange::State),
                (InspectorItem::Labels, IssueChange::Labels),
                (InspectorItem::Assignees, IssueChange::Assignees),
            ]
            .into_iter()
            .filter(|(_, change)| self.withheld(change).is_none())
            .map(|(item, _)| item),
        );
        items.extend(
            self.pull_requests()
                .iter()
                .filter(|pull_request| !pull_request.url.is_empty())
                .map(|pull_request| InspectorItem::PullRequest(pull_request.url.clone())),
        );
        items.extend(
            self.linked_sessions()
                .into_iter()
                .map(|linked| InspectorItem::Session(linked.session)),
        );
        items.push(InspectorItem::Open);
        items
    }

    /// The pull requests the selected issue names, those closing it first.
    pub fn pull_requests(&self) -> Vec<&IssueLinkedPullRequest> {
        let mut named = self
            .selected()
            .and_then(|at| self.details.get(&at))
            .and_then(HeldIssue::detail)
            .map(|detail| detail.linked_pull_requests.iter().collect::<Vec<_>>())
            .unwrap_or_default();
        named.sort_by_key(|pull_request| !pull_request.closes_issue);
        named
    }

    /// The item focus stands on in the inspector: the first where the one
    /// chosen is no longer offered.
    pub fn inspected(&self) -> InspectorItem {
        if self.inspector_items().contains(&self.inspected) {
            self.inspected.clone()
        } else {
            InspectorItem::default()
        }
    }

    pub fn inspect_next(&mut self) {
        self.inspect(1);
    }

    pub fn inspect_previous(&mut self) {
        self.inspect(-1);
    }

    fn inspect(&mut self, by: isize) {
        let items = self.inspector_items();
        let at = items
            .iter()
            .position(|item| *item == self.inspected())
            .unwrap_or(0);
        self.inspected = items[at.saturating_add_signed(by).min(items.len() - 1)].clone();
    }

    /// Carries out `item` of the inspector, focus moving onto it.
    pub fn activate(&mut self, item: &InspectorItem) -> IssuesOutcome {
        self.inspected = item.clone();
        match item {
            InspectorItem::Start => return self.start_session(),
            InspectorItem::Link => self.open_link_sheet(),
            InspectorItem::State => self.open_state_sheet(),
            InspectorItem::Labels => self.open_labels_sheet(),
            InspectorItem::Assignees => self.open_assignees_sheet(),
            InspectorItem::PullRequest(url) => {
                return plain::web_url(url).map_or(IssuesOutcome::Nothing, |url| {
                    IssuesOutcome::OpenLink(url.to_owned())
                });
            }
            InspectorItem::Session(session) => {
                return IssuesOutcome::OpenSession(session.clone());
            }
            InspectorItem::Open => return self.open_on_tracker(),
        }
        IssuesOutcome::Nothing
    }
}

/// What `event` says happened, after who did it: "added the label bug".
pub fn event_words(event: &IssueEvent) -> String {
    let said = |text: &Option<String>| {
        text.as_deref()
            .map(plain::one_line)
            .filter(|text| !text.is_empty())
    };
    match event.kind {
        IssueEventKind::Closed => match event
            .state
            .as_ref()
            .and_then(|state| said(&state.close_reason))
        {
            Some(reason) => format!("closed this as {}", reason.to_lowercase().replace('_', " ")),
            None => "closed this".to_owned(),
        },
        IssueEventKind::Reopened => "reopened this".to_owned(),
        IssueEventKind::Labeled => match said(&event.label) {
            Some(label) => format!("added the label {label}"),
            None => "added a label".to_owned(),
        },
        IssueEventKind::Unlabeled => match said(&event.label) {
            Some(label) => format!("removed the label {label}"),
            None => "removed a label".to_owned(),
        },
        IssueEventKind::Assigned => match said(&event.assignee) {
            Some(login) => format!("assigned @{login}"),
            None => "assigned someone".to_owned(),
        },
        IssueEventKind::Unassigned => match said(&event.assignee) {
            Some(login) => format!("unassigned @{login}"),
            None => "unassigned someone".to_owned(),
        },
        IssueEventKind::Renamed => match (said(&event.previous_title), said(&event.title)) {
            (Some(before), Some(after)) => format!("renamed this from “{before}” to “{after}”"),
            (None, Some(after)) => format!("renamed this to “{after}”"),
            _ => "renamed this".to_owned(),
        },
        IssueEventKind::Referenced => match said(&event.source_title) {
            Some(source) => format!("mentioned this in “{source}”"),
            None => "mentioned this elsewhere".to_owned(),
        },
        IssueEventKind::StateChanged => match event
            .state
            .as_ref()
            .map(|state| plain::one_line(&state.name))
        {
            Some(state) if !state.is_empty() => format!("moved this to {state}"),
            _ => "moved this to another state".to_owned(),
        },
        IssueEventKind::Unknown => "changed this issue".to_owned(),
    }
}

/// The emoji a reaction is shown as, where this build knows it.
pub const fn reaction_glyph(kind: IssueReactionKind) -> Option<&'static str> {
    Some(match kind {
        IssueReactionKind::ThumbsUp => "👍",
        IssueReactionKind::ThumbsDown => "👎",
        IssueReactionKind::Laugh => "😄",
        IssueReactionKind::Hooray => "🎉",
        IssueReactionKind::Confused => "😕",
        IssueReactionKind::Heart => "❤️",
        IssueReactionKind::Rocket => "🚀",
        IssueReactionKind::Eyes => "👀",
        IssueReactionKind::Unknown => return None,
    })
}
