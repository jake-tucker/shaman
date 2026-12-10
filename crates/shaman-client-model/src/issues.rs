//! The Issues browser: issues across every Server this Client reaches, read,
//! filtered, changed and started from the same way in every Client (ADR-0084,
//! ADR-0110).
//!
//! Three parts stand side by side. The inbox lists the issues of every
//! Workspace's Issue Scopes, merged across Origins and each shown once
//! however many Servers list it; the reader shows the one selected whole; the
//! inspector shows how it stands, what it is linked to, and what may be done
//! with it. Over them stands at most one [`IssuesSheet`]: the views, the
//! filters, a picker, a comment being written, an issue being edited or
//! filed.
//!
//! The model carries out nothing itself. Every act queues an [`IssuesAsk`],
//! numbered, which `shaman-client-runtime` carries out on the Server it names
//! and answers with an [`IssuesAnswer`] of the same number, fed back through
//! [`IssuesBrowser::take_answer`]. Three rules keep what is shown true:
//!
//! - An answer settles only the ask it is numbered to. One the browser no
//!   longer waits on — its filter changed, its sheet closed — says nothing.
//! - One change to an issue is under way at a time, and another is refused
//!   aloud. So is a second change to one Session's links, and to the Saved
//!   Views.
//! - A read begun before a change was answered may have been made before the
//!   change, so it never takes its place: an issue's detail is read again,
//!   and a listing shows what the change answered over what it read.
//!
//! Anyone may write an issue, so what one says is made plain as it is taken
//! in ([`plain`]), and names its tracker keeps as it spells them — labels,
//! logins, states — are made plain where a Client shows them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use shaman_protocol::{
    IssueDetail, IssueLinkRequest, IssueRef, IssueScopeRef, IssueSummary, IssueTrackerKind,
    Outlook, PullRequestRef, SessionReference, SessionTimestamp, Workspace,
};

use crate::{
    forge_guidance::{Guidance, GuidanceAction, countdown_changes_at},
    status::StatusRole,
};

/// What `$result` answered as the kind of response `$kind` names, or the
/// failure of a Server answering something else.
macro_rules! answered {
    ($result:expr, $kind:ident) => {
        $result.and_then(|response| match response {
            $crate::issues::IssuesResponse::$kind(answer) => Ok(answer),
            _ => Err($crate::issues::IssueFailure::new(
                None,
                "the server answered something else",
            )),
        })
    };
}

mod asks;
mod creating;
mod filter;
mod inbox;
mod linking;
pub mod plain;
mod reader;
mod sheets;
mod views;

pub use asks::{
    IssueFailure, IssuesAnswer, IssuesAsk, IssuesRequest, IssuesResponse, guidance_words,
};
pub use creating::{
    ActiveSession, CreateField, CreateSheet, CreateStep, CreateTarget, TemplateRow,
};
pub use filter::{
    FilterChoice, InboxFilter, Involvement, OriginScope, Preset, ViewId, ViewReading,
};
pub use inbox::{InboxRow, InboxStanding, IssuesBanner};
pub use linking::{LinkRow, LinkSheet, LinkedSessionReading};
pub use reader::{
    InspectorItem, IssueChange, IssueReading, IssueStanding, ThreadItem, ThreadPlace, event_words,
    reaction_glyph,
};
pub use sheets::{
    ChoiceRow, ChoicesSheet, CommentSheet, EditSheet, FilterKind, FilterRow, FiltersSheet,
    IssuesSheet, PickerKind, REACTIONS, ReactionsSheet, StateSheet, TextField, WorkspaceFilter,
};
pub use views::{Naming, ViewRow, ViewsSheet};

#[cfg(test)]
mod tests;

/// What the browser is called.
pub const ISSUES: &str = "Issues";
/// This machine's own Server, beside the Remotes by their names.
pub const THIS_MACHINE: &str = "This machine";
/// What anything read and not yet answered says meanwhile.
pub const READING: &str = "Reading…";
/// What an issue read in the inbox and not yet whole says meanwhile.
pub const READING_ISSUE: &str = "Reading this issue…";
/// What an ask comes to whose answer can no longer come.
const RUN_ENDED: &str = "the connection to the server was lost";
/// The act beginning a Session from an issue.
pub const START_A_SESSION: &str = "Start a session";
/// The act opening the Sessions an issue may be linked to.
pub const LINK_TO_SESSION: &str = "Link to session…";

/// How long an issue read whole goes on being shown without being read again
/// as it is turned back to.
const REREAD_AFTER_MS: u64 = 60_000;
/// How many issues are read whole at once while the reader moves through the
/// inbox: past it, only the one they stop on is read.
const DETAILS_AT_ONCE: usize = 3;
/// How many issues read whole are kept to be turned back to.
const DETAILS_KEPT: usize = 32;
/// How many changed issues are remembered as they were changed to.
const CHANGES_KEPT: usize = 256;
/// The least time between two readings of a listing the browser makes of its
/// own accord once a rate limit has run out.
const RESUME_EVERY_MS: u64 = 30_000;

/// What `tracker` is called, where this build knows it.
pub const fn tracker_name(tracker: IssueTrackerKind) -> &'static str {
    match tracker {
        IssueTrackerKind::GitHub => "GitHub",
        IssueTrackerKind::Unknown => "its tracker",
    }
}

/// An issue as the Server `origin` names reaches it.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct IssueAt {
    pub origin: Outlook,
    /// The issue, as every comparison reads it.
    pub issue: IssueRef,
}

impl IssueAt {
    pub fn new(origin: Outlook, issue: &IssueRef) -> Self {
        Self {
            origin,
            issue: issue.normalized(),
        }
    }
}

/// What names an issue whichever Server reaches it: its tracker, host, site,
/// scope and key, and not the connection one Server reaches it through.
pub(crate) fn canonical(issue: &IssueRef) -> IssueRef {
    IssueRef {
        connection_id: None,
        ..issue.normalized()
    }
}

fn canonical_scope(scope: &IssueScopeRef) -> IssueScopeRef {
    IssueScopeRef {
        connection_id: None,
        ..scope.normalized()
    }
}

/// Which part holds the keys.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IssuesFocus {
    #[default]
    Inbox,
    Reader,
    Inspector,
}

/// What an act came to, said once.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssuesNotice {
    pub text: String,
    pub role: StatusRole,
}

/// What an act of the browser's asks of its Client, beyond what the browser
/// does itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssuesOutcome {
    Nothing,
    /// Open a web page, its address already judged safe to open.
    OpenLink(String),
    /// Leave for a Session.
    OpenSession(SessionReference),
    /// Leave for a Landing ready to begin a Session from an issue.
    StartSession(Box<StartFromIssue>),
    /// Open this machine's Settings on its Integrations.
    OpenIntegrationsSettings,
}

/// What a Session begun from an issue is begun with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StartFromIssue {
    /// The Server to begin it on.
    pub origin: Outlook,
    pub link: IssueLinkRequest,
    /// The Workspace the issue belongs to, where it plainly belongs to one:
    /// none where no Workspace holds its scope or several do alike, which the
    /// reader chooses among.
    pub workspace: Option<Workspace>,
}

/// An issue as a change answered it, kept to stand over reads that began
/// before it, or that a search index has yet to catch up with.
#[derive(Clone, Debug)]
struct Changed {
    /// The last ask made when the change was answered: a read numbered no
    /// higher may have been made before it.
    through: u64,
    summary: IssueSummary,
    /// Whether the change filed the issue.
    filed: bool,
}

/// What an ask not yet answered is for.
#[derive(Clone, Debug)]
enum Pending {
    Scopes(Outlook),
    Workspaces(Outlook),
    Sessions(Outlook),
    Listing(Outlook),
    MoreListing(Outlook),
    Url(Outlook),
    /// Which protocol a Remote speaks.
    Speaks(Outlook),
    Detail(IssueAt),
    OlderComments(IssueAt),
    /// The Sessions of one Server linking an issue.
    Linked(IssueAt, Outlook),
    Candidates,
    Templates(CreateTarget),
    Create(CreateTarget),
    Change(IssueAt, IssueChange),
    Link(IssueAt, SessionReference),
    Views,
    View,
}

impl Pending {
    /// The Server asked.
    fn origin(&self) -> Option<&Outlook> {
        match self {
            Self::Scopes(origin)
            | Self::Workspaces(origin)
            | Self::Sessions(origin)
            | Self::Listing(origin)
            | Self::MoreListing(origin)
            | Self::Url(origin)
            | Self::Speaks(origin)
            | Self::Linked(_, origin) => Some(origin),
            Self::Detail(at) | Self::OlderComments(at) | Self::Change(at, _) => Some(&at.origin),
            Self::Templates(target) | Self::Create(target) => Some(&target.origin),
            Self::Link(_, session) => Some(&session.origin),
            Self::Candidates | Self::Views | Self::View => None,
        }
    }
}

/// The Issues browser.
#[derive(Clone, Debug, Default)]
pub struct IssuesBrowser {
    open: bool,
    now: u64,
    /// This machine first, then each Remote, by name.
    origins: Vec<Outlook>,
    /// How many asks have been made, which numbers the next.
    asked: u64,
    asks: Vec<IssuesAsk>,
    pending: BTreeMap<u64, Pending>,
    servers: BTreeMap<Outlook, inbox::ServerIssues>,
    scope: OriginScope,
    filter: InboxFilter,
    /// The search being typed, where one is.
    search: Option<String>,
    views: views::Views,
    /// The ask naming the issue whose address the reader gave, until they
    /// turn to something else.
    opening: Option<u64>,
    selected: Option<IssueAt>,
    /// The issue the reader last stood on, so one turned back to is read
    /// again where it was read a while ago, and one stayed on is not.
    turned_to: Option<IssueAt>,
    focus: IssuesFocus,
    /// Whether the reader stepped from the inbox into an issue, which is what
    /// a Client with room for one part shows.
    drilled: bool,
    inspected: InspectorItem,
    details: BTreeMap<IssueAt, reader::HeldIssue>,
    /// The pull requests the issues read since this was last taken name, by
    /// the Server each was read through: how they stand is asked once a
    /// reading.
    pull_requests_read: Vec<(Outlook, Vec<PullRequestRef>)>,
    /// The changes under way, one to an issue.
    changing: BTreeMap<IssueAt, (u64, IssueChange)>,
    changed: BTreeMap<IssueAt, Changed>,
    /// The Sessions whose links are being changed, one change to each.
    linking: HashMap<SessionReference, u64>,
    sessions: BTreeMap<Outlook, linking::ServerSessions>,
    timeline_hidden: bool,
    sheet: Option<IssuesSheet>,
    /// Sheets closed as what they asked was under way, by the ask: what was
    /// typed is given back should it fail.
    sent: BTreeMap<u64, IssuesSheet>,
    /// Sheets whose ask failed once they were closed, to be opened again as
    /// they were.
    given_back: Vec<IssuesSheet>,
    notice: Option<IssuesNotice>,
}

impl IssuesBrowser {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The reader came to the browser, `remotes` being the Remotes this
    /// machine is paired with: what each Server holds is read afresh, what
    /// was last read of it shown meanwhile.
    pub fn arrive(&mut self, remotes: impl IntoIterator<Item = String>) {
        self.set_remotes(remotes);
        self.open = true;
        self.focus = IssuesFocus::Inbox;
        self.drilled = false;
        self.reread();
    }

    /// Reads everything shown and the Saved Views afresh, the reader left
    /// where they stand, as a run begun in an ended one's place does.
    pub fn reread(&mut self) {
        self.read_views();
        self.refresh();
    }

    /// The reader left the browser. A change under way goes on, and what was
    /// read and typed is kept for their coming back.
    pub fn leave(&mut self) {
        self.open = false;
        self.opening = None;
        self.search = None;
        self.notice = None;
    }

    /// The Remotes this machine is paired with are `remotes`: one no longer
    /// among them takes what was read of it along, with whatever sheet was
    /// open on it, and one newly among them is read.
    pub fn set_remotes(&mut self, remotes: impl IntoIterator<Item = String>) {
        let remotes = remotes
            .into_iter()
            .map(Outlook::Remote)
            .collect::<BTreeSet<_>>();
        let origins = std::iter::once(Outlook::Local)
            .chain(remotes)
            .collect::<Vec<_>>();
        if origins == self.origins {
            return;
        }
        let kept = |origin: &Outlook| origins.contains(origin);
        self.servers.retain(|origin, _| kept(origin));
        self.sessions.retain(|origin, _| kept(origin));
        self.details.retain(|at, _| kept(&at.origin));
        self.changing.retain(|at, _| kept(&at.origin));
        self.changed.retain(|at, _| kept(&at.origin));
        self.linking.retain(|session, _| kept(&session.origin));
        self.sent.retain(|_, sheet| sheet.origin().is_none_or(kept));
        self.given_back
            .retain(|sheet| sheet.origin().is_none_or(kept));
        // What one no longer paired answers is of nothing held any longer.
        self.pending
            .retain(|_, pending| pending.origin().is_none_or(kept));
        if let Some(gone) = self
            .sheet
            .as_ref()
            .and_then(IssuesSheet::origin)
            .filter(|origin| !kept(origin))
            .and_then(Outlook::remote_name)
            .map(str::to_owned)
        {
            self.sheet = None;
            self.say(
                format!("{gone} is no longer paired with this machine"),
                StatusRole::Warning,
            );
        }
        if self.selected.as_ref().is_some_and(|at| !kept(&at.origin)) {
            self.selected = None;
        }
        if matches!(&self.scope, OriginScope::One(one) if !kept(one)) {
            self.scope = OriginScope::Everywhere;
        }
        let gained = origins
            .iter()
            .filter(|origin| !self.origins.contains(origin))
            .cloned()
            .collect::<Vec<_>>();
        self.origins = origins;
        if self.open {
            for origin in gained {
                self.read_server(&origin);
            }
            self.read_what_is_shown();
        }
    }

    /// The Servers read, this machine's first.
    pub fn origins(&self) -> &[Outlook] {
        &self.origins
    }

    /// Keeps the issue shown selected as the list around it changes, now
    /// that the reader has something to do with it: until then the first
    /// listed stands selected, whichever that comes to be.
    fn stay(&mut self) {
        self.selected = self.selected();
    }

    /// Reads everything shown afresh.
    pub fn refresh(&mut self) {
        self.stay();
        for origin in self.origins.clone() {
            self.read_server(&origin);
            if let Some(server) = self.servers.get_mut(&origin) {
                server.forget_request();
            }
        }
        if let Some(held) = self
            .selected()
            .and_then(|selected| self.details.get_mut(&selected))
        {
            held.make_stale();
        }
        self.read_what_is_shown();
    }

    fn read_server(&mut self, origin: &Outlook) {
        for (pending, request) in [
            (Pending::Scopes(origin.clone()), IssuesRequest::Scopes),
            (
                Pending::Workspaces(origin.clone()),
                IssuesRequest::Workspaces,
            ),
        ] {
            self.ask(origin, pending, request);
        }
        // This machine's own Server speaks as this Client does.
        if matches!(origin, Outlook::Remote(_)) {
            let id = self.ask(
                origin,
                Pending::Speaks(origin.clone()),
                IssuesRequest::Speaks,
            );
            self.servers
                .entry(origin.clone())
                .or_default()
                .ask_what_it_speaks(id);
        }
    }

    /// The Client stands in `workspace` on `origin`'s Server, which lists a
    /// Workspace only once something was done there: it is known by this
    /// until then.
    pub fn stand_in(&mut self, origin: Outlook, workspace: Workspace) {
        self.servers.entry(origin).or_default().stood_in = Some(workspace);
    }

    /// Reads what the parts now show and does not yet hold: the listings the
    /// filter asks of the Servers in scope, and the issue selected.
    fn read_what_is_shown(&mut self) {
        if self.open {
            self.read_listings();
            self.read_selected();
        }
    }

    /// Tells the browser the time, which failures, countdowns and ages are
    /// worded at, and reads again what a rate limit held back once it has run
    /// out. A Client tells it before drawing, and wakes to draw again at
    /// [`Self::countdown_changes_at`].
    pub fn tick(&mut self, now: SessionTimestamp) {
        self.now = now.0;
        if self.open {
            self.resume();
            self.resume_selected();
        }
    }

    pub fn now(&self) -> SessionTimestamp {
        SessionTimestamp(self.now)
    }

    /// The next moment a countdown the browser shows reads differently, where
    /// it shows one: the only moment a Client need draw it again of its own
    /// accord.
    pub fn countdown_changes_at(&self) -> Option<SessionTimestamp> {
        self.banners()
            .into_iter()
            .map(|banner| banner.guidance)
            .chain(
                self.reading()
                    .and_then(|reading| reading.problem.map(|problem| *problem)),
            )
            .filter_map(|guidance: Guidance| guidance.resumes_at)
            .filter_map(|resumes| countdown_changes_at(resumes, self.now()))
            .min()
    }

    /// The pull requests the issues read since this was last asked name.
    pub(crate) fn take_pull_requests_read(&mut self) -> Vec<(Outlook, Vec<PullRequestRef>)> {
        std::mem::take(&mut self.pull_requests_read)
    }

    pub fn take_asks(&mut self) -> Vec<IssuesAsk> {
        std::mem::take(&mut self.asks)
    }

    fn ask(&mut self, origin: &Outlook, pending: Pending, request: IssuesRequest) -> u64 {
        self.asked += 1;
        self.pending.insert(self.asked, pending);
        self.asks.push(IssuesAsk {
            id: self.asked,
            origin: origin.clone(),
            request,
        });
        self.asked
    }

    pub fn focus(&self) -> IssuesFocus {
        self.focus
    }

    pub fn set_focus(&mut self, focus: IssuesFocus) {
        self.opening = None;
        if focus != IssuesFocus::Inbox {
            self.stay();
        }
        self.focus = focus;
        self.drilled = focus != IssuesFocus::Inbox;
    }

    /// Whether an issue is stepped into, which a Client with room for one
    /// part shows in the inbox's place.
    pub fn is_drilled(&self) -> bool {
        self.drilled
    }

    pub fn notice(&self) -> Option<&IssuesNotice> {
        self.notice.as_ref()
    }

    /// Says aloud why an act the Client was asked for could not be done.
    pub fn refuse(&mut self, why: impl Into<String>) {
        self.say(why, StatusRole::Warning);
    }

    /// Takes the last notice away, as the reader's next act does.
    pub fn dismiss_notice(&mut self) {
        self.notice = None;
    }

    /// Says `text` once. With nobody there to see it, what went wrong is
    /// said with whatever else does, and never gives way to what went well.
    fn say(&mut self, text: impl Into<String>, role: StatusRole) {
        let mut text = text.into();
        let wrong = |role| matches!(role, StatusRole::Warning | StatusRole::Error);
        if !self.open
            && let Some(unseen) = self.notice.take_if(|notice| wrong(notice.role))
        {
            if !wrong(role) || unseen.text == text {
                self.notice = Some(unseen);
                return;
            }
            text = format!("{}. {text}", unseen.text);
        }
        self.notice = Some(IssuesNotice { text, role });
    }

    /// What the first thing said to be wrong offers to do about it, which a
    /// key carries out where no pointer does.
    pub fn offered_action(&self) -> Option<GuidanceAction> {
        self.banners()
            .into_iter()
            .find_map(|banner| banner.guidance.action)
            .or_else(|| self.reading()?.problem?.action)
    }

    /// Carries out what an error's guidance offers.
    pub fn act_on(&self, action: GuidanceAction) -> IssuesOutcome {
        match action {
            GuidanceAction::OpenIntegrationsSettings => IssuesOutcome::OpenIntegrationsSettings,
        }
    }

    /// Takes in what a Server answered.
    pub fn take_answer(&mut self, answer: IssuesAnswer) {
        self.settle_answer(answer);
        self.read_what_is_shown();
    }

    fn settle_answer(&mut self, answer: IssuesAnswer) {
        let IssuesAnswer { id, result } = answer;
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        match pending {
            Pending::Scopes(origin) => self.take_scopes(&origin, result),
            Pending::Workspaces(origin) => self.take_workspaces(&origin, result),
            Pending::Sessions(origin) => self.take_sessions(id, &origin, result),
            Pending::Listing(origin) => self.take_listing(id, &origin, result),
            Pending::MoreListing(origin) => self.take_more(id, &origin, result),
            Pending::Url(origin) => self.take_url(id, origin, result),
            Pending::Speaks(origin) => self.take_what_it_speaks(id, &origin, result),
            Pending::Detail(at) => self.take_detail(id, &at, result),
            Pending::OlderComments(at) => self.take_older_comments(id, &at, result),
            Pending::Linked(at, server) => self.take_linked(id, &at, &server, result),
            Pending::Candidates => self.take_candidates(id, result),
            Pending::Templates(target) => self.take_templates(id, &target, result),
            Pending::Create(target) => self.take_created(id, &target, result),
            Pending::Change(at, change) => self.take_change(id, &at, change, result),
            Pending::Link(at, session) => self.take_link(id, &at, &session, result),
            Pending::Views => self.take_views(id, result),
            Pending::View => self.take_view(id, result),
        }
    }

    /// The run carrying out what was asked ended, and with it every answer
    /// still owed. Each ask fails as one its Server never answered, so a
    /// change under way is let go of and what was typed for it given back;
    /// what was read stays, to be read again as [`Self::refresh`] has it.
    pub fn note_run_ended(&mut self) {
        self.asks.clear();
        for id in self.pending.keys().copied().collect::<Vec<_>>() {
            self.settle_answer(IssuesAnswer {
                id,
                result: Err(IssueFailure::new(None, RUN_ENDED)),
            });
        }
        // Settling one may have asked for another, which nobody carries out.
        self.asks.clear();
        self.pending.clear();
        self.opening = None;
        for server in self.servers.values_mut() {
            server.forget_owed();
        }
        for held in self.details.values_mut() {
            held.forget_owed();
        }
        self.views.forget_owed();
    }

    /// Takes `detail` as what a change answered of `at`: the truth over any
    /// read begun before now.
    fn take_changed(&mut self, at: &IssueAt, mut detail: IssueDetail, filed: bool) {
        plain::detail(&mut detail);
        self.remember_change(at, detail.summary.clone(), filed);
        self.details
            .entry(at.clone())
            .or_default()
            .take_written(detail, self.now, self.asked);
    }

    /// Remembers that a change answered `at` as `summary`, showing it so
    /// wherever it is listed.
    fn remember_change(&mut self, at: &IssueAt, summary: IssueSummary, filed: bool) {
        if let Some(server) = self.servers.get_mut(&at.origin) {
            server.show(at, &summary);
        }
        let filed = filed || self.changed.get(at).is_some_and(|changed| changed.filed);
        self.changed.insert(
            at.clone(),
            Changed {
                through: self.asked,
                summary,
                filed,
            },
        );
        while self.changed.len() > CHANGES_KEPT {
            let oldest = self
                .changed
                .iter()
                .min_by_key(|(_, changed)| changed.through)
                .map(|(at, _)| at.clone())
                .expect("more are kept than none");
            self.changed.remove(&oldest);
        }
    }
}
