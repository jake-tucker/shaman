//! Settings → Integrations: this machine's Forge Hosts, how each stands and
//! how it is signed in, managed the same way from every Client (ADR-0084,
//! ADR-0109).
//!
//! The tab lists GitHub hosts under one heading, `github.com` always first
//! since it needs no configuring, then every other host this machine's
//! Server reaches — found through `gh`, or added by hand — and at the foot a
//! way to add one. The heading leaves room for the Issue Trackers that come
//! later. Beside the list, or in its place where there is no room, stands the
//! focused host: whether it is on, a re-check, whom it is signed in as and
//! where that sign-in came from, the account `gh` is asked for, the SSH
//! aliases a remote may name it by, and, for a host added by hand, its
//! removal. A personal access token is set, checked live against the host,
//! saved or removed in a subview of its own, stepped into and back out of;
//! the token is never shown, nor kept past the subview.
//!
//! Everything here is this machine's own Server's administration, which no
//! Pairing carries: a Remote's hosts are signed in on the Remote, and a
//! Client reads no more of them than the redacted standing any Peer may,
//! which [`IntegrationsSettings::read_status`] asks for and the centralized
//! guidance in [`crate::forge_guidance`] words.
//!
//! The model carries out nothing itself. Every act queues a [`ForgeAsk`],
//! which `shaman-client-runtime` carries out and answers with a
//! [`ForgeAnswer`], fed back through [`IntegrationsSettings::take_answer`].

use std::collections::{BTreeMap, HashMap};

use shaman_protocol::{
    ForgeAdministration, ForgeAuthSource, ForgeErrorKind, ForgeHostConfig, ForgeHostDiagnostics,
    ForgeHostStatus, ForgeKind, ForgeSavedToken, ForgeStatus, ForgeStorageTier, ForgeTokenCheck,
    Outlook, SessionTimestamp, forge_host_name,
};

use crate::{
    forge_guidance::{ErrorGuidance, GITHUB_DOT_COM, GuidanceContext},
    status::StatusRole,
};

#[cfg(test)]
mod tests;

/// What heads the hosts the tab lists.
pub const GITHUB_HOSTS_HEADING: &str = "GitHub hosts";
/// The row at the foot of the hosts that adds one.
pub const ADD_GITHUB_HOST: &str = "+ Add GitHub host…";
/// What the tab is called where a subview names the way back to it.
pub const INTEGRATIONS: &str = "Integrations";
/// What the token subview is called.
pub const PERSONAL_ACCESS_TOKEN: &str = "Personal access token";
/// Which scopes a token is told to carry.
pub const TOKEN_SCOPES: &str = "Use a fine-grained token with read and write access to contents, \
                                issues and pull requests, or a classic token with the repo and \
                                read:org scopes";
/// What an emptied preferred user reads as, and leaves `gh` to choose.
pub const NO_PREFERRED_USER: &str = "gh's active account";
/// The first `gh` that lists its accounts as JSON, so Shaman finds every
/// host it is signed in to.
pub const GH_LISTS_ACCOUNTS_FROM: &str = "2.81.0";

/// A personal access token as the reader typed it: never shown, never
/// logged, and dropped once the subview it was typed in closes.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct TokenText(String);

impl std::fmt::Debug for TokenText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TokenText(<redacted>)")
    }
}

impl TokenText {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The token itself, for the one request that carries it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }

    /// The token as it is drawn: one dot a character, none of it shown.
    pub fn masked(&self) -> String {
        "•".repeat(self.0.chars().count())
    }
}

/// What the model asks of this machine's Server's Forge, or of an Outlook's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ForgeAsk {
    /// `GET /v1/forge/hosts`: every host and how `gh` stands.
    Administration,
    /// `POST /v1/forge/hosts/{host}/recheck`.
    Recheck { host: String },
    /// `PUT /v1/forge/hosts/{host}`.
    PutHost {
        host: String,
        config: ForgeHostConfig,
    },
    /// `DELETE /v1/forge/hosts/{host}`.
    RemoveHost { host: String },
    /// `POST /v1/forge/hosts/{host}/token/check`.
    CheckToken { host: String, token: TokenText },
    /// `PUT /v1/forge/hosts/{host}/token`.
    SaveToken { host: String, token: TokenText },
    /// `DELETE /v1/forge/hosts/{host}/token`.
    RemoveToken { host: String },
    /// `GET /v1/forge/status` of the Server `origin` names: the redacted
    /// standing a Peer may read of a Remote's hosts.
    Status { origin: Outlook },
}

/// Why an ask failed: the Forge's own kind where it said one, and the
/// Server's words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ForgeFailure {
    pub kind: Option<ForgeErrorKind>,
    pub message: String,
}

impl ForgeFailure {
    pub fn new(kind: Option<ForgeErrorKind>, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The failure as a reader is told it of `host` on this machine: the
    /// centralized guidance where the Forge said why, otherwise the
    /// Server's own words.
    pub fn words(&self, host: Option<&str>, now: SessionTimestamp) -> String {
        match self.kind {
            Some(kind) => kind.guidance(&GuidanceContext::local(host, now)).message,
            None => self.message.clone(),
        }
    }
}

/// What an ask came to, carried back by the runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ForgeAnswer {
    /// What [`ForgeAsk::Administration`] read.
    Administration(Result<Box<ForgeAdministration>, ForgeFailure>),
    /// What [`ForgeAsk::Recheck`], [`ForgeAsk::PutHost`] or
    /// [`ForgeAsk::SaveToken`] left the host standing as.
    Host {
        ask: ForgeAsk,
        result: Result<Box<ForgeHostDiagnostics>, ForgeFailure>,
    },
    /// Whom [`ForgeAsk::CheckToken`]'s token speaks for.
    TokenChecked {
        ask: ForgeAsk,
        result: Result<ForgeTokenCheck, ForgeFailure>,
    },
    /// What [`ForgeAsk::RemoveHost`] or [`ForgeAsk::RemoveToken`] came to.
    Removed {
        ask: ForgeAsk,
        result: Result<(), ForgeFailure>,
    },
    /// What [`ForgeAsk::Status`] read of `origin`.
    Status {
        origin: Outlook,
        result: Result<ForgeStatus, ForgeFailure>,
    },
}

/// A row of the host list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntegrationsEntry {
    /// A line heading a group of rows, which focus passes over.
    Heading(&'static str),
    Host(Box<HostReading>),
    /// The way to add a host, at the foot.
    AddHost,
}

/// What focus stands on in the host list, by identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntegrationsRow {
    Host(String),
    AddHost,
}

/// How a host stands, as its row's mark shows it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostStanding {
    /// Nothing read of it yet, or a re-check under way.
    Checking,
    SignedIn,
    /// Signed in, its rate limit spent for now.
    RateLimited,
    NotSignedIn,
    /// Turned off in this machine's settings.
    Off,
    /// Signed in, but the host could not be reached as things stand.
    Trouble,
}

impl HostStanding {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking…",
            Self::SignedIn => "Signed in",
            Self::RateLimited => "Rate limited",
            Self::NotSignedIn => "Not signed in",
            Self::Off => "Off",
            Self::Trouble => "Not answering",
        }
    }

    /// The status role its mark is painted in, where it takes one: an off
    /// host is a choice, not a condition.
    pub const fn role(self) -> Option<StatusRole> {
        match self {
            Self::Checking => Some(StatusRole::Info),
            Self::SignedIn => Some(StatusRole::Success),
            Self::RateLimited | Self::NotSignedIn => Some(StatusRole::Warning),
            Self::Trouble => Some(StatusRole::Error),
            Self::Off => None,
        }
    }
}

/// Where the sign-in a host is reached with came from, as its badge says.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AuthBadge {
    /// A token saved in this machine's settings, and where it is kept,
    /// where the Server said.
    SettingsToken(Option<ForgeStorageTier>),
    /// A variable of the Server's environment, by its name where known.
    Environment(Option<String>),
    GhCli,
    NotSignedIn,
}

impl AuthBadge {
    pub fn label(&self) -> String {
        match self {
            Self::SettingsToken(Some(ForgeStorageTier::Keychain)) => {
                "Settings token (Keychain)".into()
            }
            Self::SettingsToken(Some(ForgeStorageTier::PrivateFile)) => {
                "Settings token (Private file)".into()
            }
            Self::SettingsToken(None) => "Settings token".into(),
            Self::Environment(Some(variable)) => format!("Environment ({variable})"),
            Self::Environment(None) => "Environment".into(),
            Self::GhCli => "gh CLI".into(),
            Self::NotSignedIn => "Not signed in".into(),
        }
    }
}

/// One host, as the tab presents it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostReading {
    pub host: String,
    pub standing: HostStanding,
    pub enabled: bool,
    /// Added by hand rather than known to Shaman for itself, so it may be
    /// removed.
    pub custom: bool,
    /// Whom it is signed in as, `@login`.
    pub identity: Option<String>,
    pub auth: AuthBadge,
    /// The token saved for it, where one is.
    pub saved_token: Option<ForgeSavedToken>,
    pub preferred_user: Option<String>,
    pub ssh_aliases: Vec<String>,
    /// Why it cannot be used as things stand, in words, where it cannot.
    pub problem: Option<String>,
    /// An act on it under way, where one is.
    pub busy: Option<HostBusy>,
}

/// An act on one host the Server has not yet answered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostBusy {
    Rechecking,
    Saving,
    RemovingHost,
    RemovingToken,
}

impl HostBusy {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rechecking => "Checking…",
            Self::Saving => "Saving…",
            Self::RemovingHost => "Removing…",
            Self::RemovingToken => "Removing the token…",
        }
    }
}

/// One thing the reader may do with the focused host.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum HostItem {
    Enabled,
    Recheck,
    Token,
    PreferredUser,
    SshAliases,
    /// Offered for a host added by hand alone.
    RemoveHost,
}

/// One of the focused host's items, as drawn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostItemReading {
    pub item: HostItem,
    pub label: &'static str,
    /// What it stands at, where it holds a value.
    pub value: Option<String>,
    /// Whether focus stands on it.
    pub focused: bool,
    /// What confirming it asks, where it was asked once and asks again.
    pub confirming: Option<String>,
}

/// A subview standing in the host's place, stepped into and back out of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntegrationsSheet {
    Token(TokenSheet),
    AddHost(AddHostSheet),
    PreferredUser(PreferredUserSheet),
    SshAliases(SshAliasesSheet),
}

impl IntegrationsSheet {
    /// The way back, and where the subview stands: `← Integrations /
    /// github.com / Personal access token`.
    pub fn breadcrumb(&self) -> String {
        let (host, title) = match self {
            Self::Token(sheet) => (Some(sheet.host.as_str()), PERSONAL_ACCESS_TOKEN),
            Self::AddHost(_) => (None, "Add GitHub host"),
            Self::PreferredUser(sheet) => (Some(sheet.host.as_str()), "Preferred gh user"),
            Self::SshAliases(sheet) => (Some(sheet.host.as_str()), "SSH aliases"),
        };
        match host {
            Some(host) => format!("← {INTEGRATIONS} / {host} / {title}"),
            None => format!("← {INTEGRATIONS} / {title}"),
        }
    }
}

/// Where the token subview's focus stands.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TokenFocus {
    #[default]
    Input,
    /// Removing the token already saved, offered where one is.
    Remove,
}

/// How the token typed stands against the host.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum TokenCheck {
    /// Not yet checked since it was last typed.
    #[default]
    Unchecked,
    Checking,
    /// The host says it speaks for `login`.
    Valid {
        login: String,
    },
    /// The host refused it, or could not be asked.
    Invalid {
        message: String,
    },
}

/// The personal access token subview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenSheet {
    pub host: String,
    pub draft: TokenText,
    pub check: TokenCheck,
    pub focus: TokenFocus,
    /// Whether removing the saved token was asked once, and is asked again.
    pub remove_armed: bool,
    pub saving: bool,
    pub removing: bool,
    /// Why the last save or removal failed.
    pub failure: Option<String>,
}

impl TokenSheet {
    /// What Enter does from the input as things stand.
    pub fn submit_label(&self) -> &'static str {
        match self.check {
            TokenCheck::Valid { .. } => "save",
            _ => "check",
        }
    }
}

/// The subview adding a host by name.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AddHostSheet {
    pub draft: String,
    /// Why the name typed is no host to add, judged as it is typed.
    pub refusal: Option<String>,
    pub adding: bool,
    pub failure: Option<String>,
}

/// The subview editing the account `gh` is asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreferredUserSheet {
    pub host: String,
    pub draft: String,
    pub saving: bool,
    pub failure: Option<String>,
}

/// The SSH aliases a host is known by, as edited in a list editor the Client
/// draws: the model judges and saves the entries it is handed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshAliasesSheet {
    pub host: String,
    pub saving: bool,
    pub refusal: Option<AliasRefusal>,
}

/// An entry the SSH aliases list refuses, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AliasRefusal {
    /// The entry's place among those handed over.
    pub index: usize,
    pub reason: String,
}

/// A removal asked once that confirming carries out.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Armed {
    host: String,
    /// How many more times removing the host is asked before it is done.
    remaining: u8,
}

/// What the last act came to, said once in the pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrationsNotice {
    pub text: String,
    pub role: StatusRole,
}

/// Where the reader's keys stand on the tab.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntegrationsLevel {
    /// The host list.
    Hosts,
    /// The focused host's items.
    Host,
    /// A subview.
    Sheet,
}

/// What activating the focused host item asks the Client to do beyond what
/// the model does itself.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Activated {
    Nothing,
    /// Open a list editor on these entries; saving hands them to
    /// [`IntegrationsSettings::save_ssh_aliases`].
    EditSshAliases(Vec<String>),
}

/// What a Remote's hosts read as.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteForgeStatus {
    Reading,
    Read(ForgeStatus),
    Failed(ForgeFailure),
}

/// Settings → Integrations, and the redacted standing of Remotes' hosts.
#[derive(Clone, Debug, Default)]
pub struct IntegrationsSettings {
    administration: Option<ForgeAdministration>,
    reading: bool,
    read_failure: Option<ForgeFailure>,
    selection: Option<IntegrationsRow>,
    /// Whether the keys stand on the focused host's items.
    in_host: bool,
    item: Option<HostItem>,
    sheet: Option<IntegrationsSheet>,
    armed: Option<Armed>,
    busy: BTreeMap<String, HostBusy>,
    notice: Option<IntegrationsNotice>,
    asks: Vec<ForgeAsk>,
    remotes: HashMap<Outlook, RemoteForgeStatus>,
    /// When the model was last told the time, which failures are worded at.
    now: u64,
}

impl IntegrationsSettings {
    /// The reader arrived on the tab: every host is read afresh, and the
    /// keys start on the host list.
    pub fn arrive(&mut self) {
        self.in_host = false;
        self.sheet = None;
        self.armed = None;
        self.notice = None;
        self.read();
    }

    /// The reader left the tab, or closed the panel: whatever was typed in a
    /// subview goes, a token above all.
    pub fn leave(&mut self) {
        self.in_host = false;
        self.sheet = None;
        self.armed = None;
    }

    /// Reads every host again, unless a read is under way.
    pub fn read(&mut self) {
        if !self.reading {
            self.reading = true;
            self.asks.push(ForgeAsk::Administration);
        }
    }

    /// Tells the model the time, which failures are worded at.
    pub fn tick(&mut self, now: SessionTimestamp) {
        self.now = now.0;
    }

    fn now(&self) -> SessionTimestamp {
        SessionTimestamp(self.now)
    }

    pub fn take_asks(&mut self) -> Vec<ForgeAsk> {
        std::mem::take(&mut self.asks)
    }

    pub fn is_reading(&self) -> bool {
        self.reading && self.administration.is_none()
    }

    /// Why the hosts could not be read, where the last read failed.
    pub fn read_failure(&self) -> Option<String> {
        self.read_failure.as_ref().map(|failure| {
            format!(
                "Couldn't read GitHub hosts: {}",
                failure.words(None, self.now())
            )
        })
    }

    pub fn notice(&self) -> Option<&IntegrationsNotice> {
        self.notice.as_ref()
    }

    pub fn sheet(&self) -> Option<&IntegrationsSheet> {
        self.sheet.as_ref()
    }

    pub fn level(&self) -> IntegrationsLevel {
        if self.sheet.is_some() {
            IntegrationsLevel::Sheet
        } else if self.in_host && self.selected_host().is_some() {
            IntegrationsLevel::Host
        } else {
            IntegrationsLevel::Hosts
        }
    }

    /// The quiet hint that `gh` is too old to list every account it is
    /// signed in to, where it is.
    pub fn gh_hint(&self) -> Option<String> {
        let gh = &self.administration.as_ref()?.gh;
        gh.upgrade_suggested.then(|| match &gh.version {
            Some(version) => format!(
                "gh {version} can't list every host it's signed in to — update gh to \
                 {GH_LISTS_ACCOUNTS_FROM} or later so Shaman finds them all"
            ),
            None => format!(
                "This gh can't list every host it's signed in to — update gh to \
                 {GH_LISTS_ACCOUNTS_FROM} or later so Shaman finds them all"
            ),
        })
    }

    /// The hosts as the server last told them, `github.com` first whether
    /// or not it was, and every other by name.
    fn hosts(&self) -> Vec<ForgeHostDiagnostics> {
        let mut hosts = self
            .administration
            .as_ref()
            .map(|administration| administration.hosts.clone())
            .unwrap_or_default();
        if !hosts.iter().any(|host| host.status.host == GITHUB_DOT_COM) {
            hosts.push(unread(GITHUB_DOT_COM));
        }
        hosts.sort_by(|a, b| {
            (a.status.host != GITHUB_DOT_COM, &a.status.host)
                .cmp(&(b.status.host != GITHUB_DOT_COM, &b.status.host))
        });
        hosts
    }

    fn host(&self, host: &str) -> Option<ForgeHostDiagnostics> {
        self.hosts()
            .into_iter()
            .find(|diagnostics| diagnostics.status.host == host)
    }

    fn reading_of(&self, diagnostics: &ForgeHostDiagnostics) -> HostReading {
        let host = diagnostics.status.host.clone();
        let read = self.administration.is_some();
        let busy = self.busy.get(&host).copied();
        let standing = if !read || busy == Some(HostBusy::Rechecking) {
            HostStanding::Checking
        } else if !diagnostics.status.enabled {
            HostStanding::Off
        } else if !diagnostics.status.authenticated {
            HostStanding::NotSignedIn
        } else if diagnostics.status.rate_limited_until.is_some()
            || matches!(
                diagnostics.problem,
                Some(ForgeErrorKind::RateLimited { .. })
            )
        {
            HostStanding::RateLimited
        } else if diagnostics.problem.is_some() {
            HostStanding::Trouble
        } else {
            HostStanding::SignedIn
        };
        let auth = match (diagnostics.auth_source, &diagnostics.saved_token) {
            (Some(ForgeAuthSource::Settings), saved) => {
                AuthBadge::SettingsToken(saved.as_ref().map(|saved| saved.storage_tier))
            }
            (Some(ForgeAuthSource::Environment), _) => {
                AuthBadge::Environment(diagnostics.environment_variable.clone())
            }
            (Some(ForgeAuthSource::GhCli), _) => AuthBadge::GhCli,
            (None, _) => AuthBadge::NotSignedIn,
        };
        let problem = diagnostics.problem.filter(|_| read).map(|kind| {
            let context = GuidanceContext::local(Some(&host), self.now());
            kind.guidance(&context).message
        });
        HostReading {
            standing,
            enabled: diagnostics.status.enabled,
            custom: diagnostics.configured && host != GITHUB_DOT_COM,
            identity: diagnostics
                .status
                .viewer_login
                .as_ref()
                .map(|login| format!("@{login}")),
            auth,
            saved_token: diagnostics.saved_token.clone(),
            preferred_user: diagnostics.config.preferred_user.clone(),
            ssh_aliases: diagnostics.config.ssh_aliases.clone(),
            problem,
            busy,
            host,
        }
    }

    /// The host list, in order: the heading, each host, and the way to add
    /// one.
    pub fn entries(&self) -> Vec<IntegrationsEntry> {
        let mut entries = vec![IntegrationsEntry::Heading(GITHUB_HOSTS_HEADING)];
        entries.extend(
            self.hosts()
                .iter()
                .map(|host| IntegrationsEntry::Host(Box::new(self.reading_of(host)))),
        );
        entries.push(IntegrationsEntry::AddHost);
        entries
    }

    fn rows(&self) -> Vec<IntegrationsRow> {
        let mut rows = self
            .hosts()
            .into_iter()
            .map(|host| IntegrationsRow::Host(host.status.host))
            .collect::<Vec<_>>();
        rows.push(IntegrationsRow::AddHost);
        rows
    }

    /// What focus stands on in the host list: the row chosen where it is
    /// still listed, and otherwise the first.
    pub fn selection(&self) -> IntegrationsRow {
        let rows = self.rows();
        self.selection
            .clone()
            .filter(|row| rows.contains(row))
            .unwrap_or_else(|| rows[0].clone())
    }

    /// The host focus stands on, where it stands on one.
    pub fn selected_host(&self) -> Option<HostReading> {
        match self.selection() {
            IntegrationsRow::Host(host) => self.host(&host).map(|host| self.reading_of(&host)),
            IntegrationsRow::AddHost => None,
        }
    }

    pub fn select_previous(&mut self) {
        self.move_selection(-1);
    }

    pub fn select_next(&mut self) {
        self.move_selection(1);
    }

    fn move_selection(&mut self, by: isize) {
        let rows = self.rows();
        let at = rows
            .iter()
            .position(|row| *row == self.selection())
            .unwrap_or(0);
        let next = (at as isize + by).rem_euclid(rows.len() as isize) as usize;
        self.focus_row(rows[next].clone());
    }

    /// Moves focus onto `row`, answering whether it is listed.
    pub fn select(&mut self, row: IntegrationsRow) -> bool {
        if !self.rows().contains(&row) {
            return false;
        }
        self.focus_row(row);
        true
    }

    fn focus_row(&mut self, row: IntegrationsRow) {
        if self.selection() != row {
            self.armed = None;
            self.item = None;
        }
        self.selection = Some(row);
    }

    /// Opens the focused row: a host onto its items, the way to add one onto
    /// its subview.
    pub fn open_selected(&mut self) {
        match self.selection() {
            IntegrationsRow::Host(_) => {
                self.in_host = true;
                self.notice = None;
            }
            IntegrationsRow::AddHost => self.open_add_host(),
        }
    }

    /// Steps back from the host's items onto the host list.
    pub fn leave_host(&mut self) {
        self.in_host = false;
        self.armed = None;
    }

    /// The focused host's items, in order.
    pub fn items(&self) -> Vec<HostItemReading> {
        let Some(host) = self.selected_host() else {
            return Vec::new();
        };
        let focused = self.focused_item();
        self.offered(&host)
            .into_iter()
            .map(|item| {
                let (label, value) = match item {
                    HostItem::Enabled => (
                        "Enabled",
                        Some(if host.enabled { "on" } else { "off" }.to_owned()),
                    ),
                    HostItem::Recheck => (
                        "Re-check",
                        (host.busy == Some(HostBusy::Rechecking))
                            .then(|| HostBusy::Rechecking.label().to_owned()),
                    ),
                    HostItem::Token => (
                        if host.saved_token.is_some() {
                            "Replace token…"
                        } else {
                            "Set token…"
                        },
                        host.saved_token.as_ref().map(|saved| saved.hint.clone()),
                    ),
                    HostItem::PreferredUser => (
                        "Preferred gh user",
                        Some(
                            host.preferred_user
                                .clone()
                                .unwrap_or_else(|| NO_PREFERRED_USER.to_owned()),
                        ),
                    ),
                    HostItem::SshAliases => (
                        "SSH aliases",
                        Some(if host.ssh_aliases.is_empty() {
                            "none".to_owned()
                        } else {
                            host.ssh_aliases.join(", ")
                        }),
                    ),
                    HostItem::RemoveHost => (
                        "Remove host",
                        (host.busy == Some(HostBusy::RemovingHost))
                            .then(|| HostBusy::RemovingHost.label().to_owned()),
                    ),
                };
                HostItemReading {
                    item,
                    label,
                    value,
                    focused: focused == Some(item),
                    confirming: (item == HostItem::RemoveHost)
                        .then(|| self.removal_confirmation(&host.host))
                        .flatten(),
                }
            })
            .collect()
    }

    fn offered(&self, host: &HostReading) -> Vec<HostItem> {
        let mut items = vec![
            HostItem::Enabled,
            HostItem::Recheck,
            HostItem::Token,
            HostItem::PreferredUser,
            HostItem::SshAliases,
        ];
        if host.custom {
            items.push(HostItem::RemoveHost);
        }
        items
    }

    /// The item focus stands on among the focused host's, the first where
    /// none was chosen or the one chosen is no longer offered.
    pub fn focused_item(&self) -> Option<HostItem> {
        let host = self.selected_host()?;
        let offered = self.offered(&host);
        self.item
            .filter(|item| offered.contains(item))
            .or_else(|| offered.first().copied())
    }

    pub fn item_previous(&mut self) {
        self.move_item(-1);
    }

    pub fn item_next(&mut self) {
        self.move_item(1);
    }

    fn move_item(&mut self, by: isize) {
        let Some(host) = self.selected_host() else {
            return;
        };
        let offered = self.offered(&host);
        let at = self
            .focused_item()
            .and_then(|item| offered.iter().position(|offered| *offered == item))
            .unwrap_or(0);
        let next = (at as isize + by).rem_euclid(offered.len() as isize) as usize;
        self.focus_item(offered[next]);
    }

    /// Moves focus onto `item` of the focused host, stepping in onto its
    /// items, answering whether it is offered.
    pub fn focus_item(&mut self, item: HostItem) -> bool {
        let Some(host) = self.selected_host() else {
            return false;
        };
        if !self.offered(&host).contains(&item) {
            return false;
        }
        if self.focused_item() != Some(item) {
            self.armed = None;
        }
        self.in_host = true;
        self.item = Some(item);
        true
    }

    /// Carries out the focused item.
    pub fn activate_item(&mut self) -> Activated {
        let (Some(host), Some(item)) = (self.selected_host(), self.focused_item()) else {
            return Activated::Nothing;
        };
        if item != HostItem::RemoveHost {
            self.armed = None;
        }
        match item {
            HostItem::Enabled => self.toggle_enabled(&host.host),
            HostItem::Recheck => self.recheck(&host.host),
            HostItem::Token => self.open_token(&host.host),
            HostItem::PreferredUser => self.open_preferred_user(&host.host),
            HostItem::SshAliases => return self.open_ssh_aliases(&host.host),
            HostItem::RemoveHost => self.remove_host(&host.host),
        }
        Activated::Nothing
    }

    /// Turns `host` on or off.
    pub fn toggle_enabled(&mut self, host: &str) {
        let Some(diagnostics) = self.host(host) else {
            return;
        };
        if self.busy.contains_key(host) {
            return;
        }
        let config = ForgeHostConfig {
            enabled: !diagnostics.status.enabled,
            ..diagnostics.config
        };
        self.put_host(host, config);
    }

    fn put_host(&mut self, host: &str, config: ForgeHostConfig) {
        self.notice = None;
        self.busy.insert(host.to_owned(), HostBusy::Saving);
        self.asks.push(ForgeAsk::PutHost {
            host: host.to_owned(),
            config,
        });
    }

    /// Reads how `host` stands afresh: `gh` asked again, and its token
    /// checked against it.
    pub fn recheck(&mut self, host: &str) {
        if self.busy.contains_key(host) {
            return;
        }
        self.notice = None;
        self.busy.insert(host.to_owned(), HostBusy::Rechecking);
        self.asks.push(ForgeAsk::Recheck {
            host: host.to_owned(),
        });
    }

    /// Asks to remove `host`, which is asked twice more before it is done:
    /// it forgets the host's settings and the token saved for it.
    pub fn remove_host(&mut self, host: &str) {
        let Some(reading) = self.host(host).map(|host| self.reading_of(&host)) else {
            return;
        };
        if !reading.custom || self.busy.contains_key(host) {
            return;
        }
        match &mut self.armed {
            Some(armed) if armed.host == host && armed.remaining > 1 => armed.remaining -= 1,
            Some(armed) if armed.host == host => {
                self.armed = None;
                self.notice = None;
                self.busy.insert(host.to_owned(), HostBusy::RemovingHost);
                self.asks.push(ForgeAsk::RemoveHost {
                    host: host.to_owned(),
                });
            }
            _ => {
                self.armed = Some(Armed {
                    host: host.to_owned(),
                    remaining: 2,
                });
            }
        }
    }

    /// What confirming the removal of `host` asks, where it was asked.
    pub fn removal_confirmation(&self, host: &str) -> Option<String> {
        let armed = self.armed.as_ref().filter(|armed| armed.host == host)?;
        Some(match armed.remaining {
            2 => format!("Remove {host}? Press again to confirm"),
            _ => format!(
                "This forgets {host}'s settings and its saved token. Press once more to remove it"
            ),
        })
    }

    /// Takes back a removal asked but not confirmed, answering whether one
    /// was.
    pub fn disarm(&mut self) -> bool {
        self.armed.take().is_some()
    }

    fn open_token(&mut self, host: &str) {
        self.notice = None;
        self.sheet = Some(IntegrationsSheet::Token(TokenSheet {
            host: host.to_owned(),
            draft: TokenText::default(),
            check: TokenCheck::Unchecked,
            focus: TokenFocus::Input,
            remove_armed: false,
            saving: false,
            removing: false,
            failure: None,
        }));
    }

    fn open_add_host(&mut self) {
        self.notice = None;
        self.sheet = Some(IntegrationsSheet::AddHost(AddHostSheet::default()));
    }

    fn open_preferred_user(&mut self, host: &str) {
        let draft = self
            .host(host)
            .and_then(|host| host.config.preferred_user)
            .unwrap_or_default();
        self.notice = None;
        self.sheet = Some(IntegrationsSheet::PreferredUser(PreferredUserSheet {
            host: host.to_owned(),
            draft,
            saving: false,
            failure: None,
        }));
    }

    fn open_ssh_aliases(&mut self, host: &str) -> Activated {
        let entries = self
            .host(host)
            .map(|host| host.config.ssh_aliases)
            .unwrap_or_default();
        self.notice = None;
        self.sheet = Some(IntegrationsSheet::SshAliases(SshAliasesSheet {
            host: host.to_owned(),
            saving: false,
            refusal: None,
        }));
        Activated::EditSshAliases(entries)
    }

    /// Closes the subview, dropping whatever was typed in it.
    pub fn close_sheet(&mut self) {
        self.sheet = None;
    }

    /// Types `text` into the subview's field, where it has one and focus
    /// stands on it. A line break is no part of any.
    pub fn insert(&mut self, text: &str) {
        let text = text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        if text.is_empty() {
            return;
        }
        match &mut self.sheet {
            Some(IntegrationsSheet::Token(sheet)) if sheet.focus == TokenFocus::Input => {
                sheet.draft.0.push_str(&text);
                sheet.check = TokenCheck::Unchecked;
                sheet.failure = None;
            }
            Some(IntegrationsSheet::AddHost(sheet)) => {
                sheet.draft.push_str(&text);
                sheet.failure = None;
                sheet.refusal = add_host_refusal(&sheet.draft, self.administration.as_ref());
            }
            Some(IntegrationsSheet::PreferredUser(sheet)) => {
                sheet.draft.push_str(&text);
                sheet.failure = None;
            }
            _ => {}
        }
    }

    /// Takes the last character off the subview's field.
    pub fn delete_backward(&mut self) {
        match &mut self.sheet {
            Some(IntegrationsSheet::Token(sheet)) if sheet.focus == TokenFocus::Input => {
                if sheet.draft.0.pop().is_some() {
                    sheet.check = TokenCheck::Unchecked;
                    sheet.failure = None;
                }
            }
            Some(IntegrationsSheet::AddHost(sheet)) => {
                sheet.draft.pop();
                sheet.failure = None;
                sheet.refusal = add_host_refusal(&sheet.draft, self.administration.as_ref());
            }
            Some(IntegrationsSheet::PreferredUser(sheet)) => {
                sheet.draft.pop();
                sheet.failure = None;
            }
            _ => {}
        }
    }

    /// Moves the token subview's focus between its field and removing the
    /// token saved, where one is.
    pub fn sheet_focus_next(&mut self) {
        let saved = self.selected_saved_token();
        if let Some(IntegrationsSheet::Token(sheet)) = &mut self.sheet {
            sheet.remove_armed = false;
            sheet.focus = match sheet.focus {
                TokenFocus::Input if saved => TokenFocus::Remove,
                _ => TokenFocus::Input,
            };
        }
    }

    fn selected_saved_token(&self) -> bool {
        let Some(IntegrationsSheet::Token(sheet)) = &self.sheet else {
            return false;
        };
        self.host(&sheet.host)
            .is_some_and(|host| host.saved_token.is_some())
    }

    /// Whether the token subview offers removing a saved token.
    pub fn offers_token_removal(&self) -> bool {
        self.selected_saved_token()
    }

    /// Carries out what the subview's focus stands on: checks the token
    /// typed, then saves it once the host takes it, or removes the saved one
    /// once confirmed; adds the host named; saves the preferred user.
    pub fn submit(&mut self) {
        match &mut self.sheet {
            Some(IntegrationsSheet::Token(sheet)) => match sheet.focus {
                TokenFocus::Remove => {
                    if sheet.removing {
                        return;
                    }
                    if !sheet.remove_armed {
                        sheet.remove_armed = true;
                        return;
                    }
                    sheet.remove_armed = false;
                    sheet.removing = true;
                    sheet.failure = None;
                    let host = sheet.host.clone();
                    self.busy.insert(host.clone(), HostBusy::RemovingToken);
                    self.asks.push(ForgeAsk::RemoveToken { host });
                }
                TokenFocus::Input => {
                    if sheet.draft.is_empty() || sheet.saving {
                        return;
                    }
                    match sheet.check {
                        TokenCheck::Checking => {}
                        TokenCheck::Valid { .. } => {
                            sheet.saving = true;
                            sheet.failure = None;
                            let ask = ForgeAsk::SaveToken {
                                host: sheet.host.clone(),
                                token: sheet.draft.clone(),
                            };
                            self.busy.insert(sheet.host.clone(), HostBusy::Saving);
                            self.asks.push(ask);
                        }
                        TokenCheck::Unchecked | TokenCheck::Invalid { .. } => {
                            sheet.check = TokenCheck::Checking;
                            self.asks.push(ForgeAsk::CheckToken {
                                host: sheet.host.clone(),
                                token: sheet.draft.clone(),
                            });
                        }
                    }
                }
            },
            Some(IntegrationsSheet::AddHost(sheet)) => {
                if sheet.adding {
                    return;
                }
                let refusal = add_host_refusal(&sheet.draft, self.administration.as_ref());
                let Some(host) = forge_host_name(&sheet.draft).filter(|_| refusal.is_none()) else {
                    sheet.refusal = refusal.or_else(|| Some(BARE_HOST.to_owned()));
                    return;
                };
                sheet.adding = true;
                sheet.failure = None;
                self.asks.push(ForgeAsk::PutHost {
                    host,
                    config: ForgeHostConfig::default(),
                });
            }
            Some(IntegrationsSheet::PreferredUser(sheet)) => {
                if sheet.saving {
                    return;
                }
                let host = sheet.host.clone();
                let user = sheet.draft.trim();
                let user = (!user.is_empty()).then(|| user.to_owned());
                sheet.saving = true;
                sheet.failure = None;
                let Some(diagnostics) = self.host(&host) else {
                    return;
                };
                let config = ForgeHostConfig {
                    preferred_user: user,
                    ..diagnostics.config
                };
                self.busy.insert(host.clone(), HostBusy::Saving);
                self.asks.push(ForgeAsk::PutHost { host, config });
            }
            Some(IntegrationsSheet::SshAliases(_)) | None => {}
        }
    }

    /// Saves `entries` as the SSH aliases of the host the subview edits,
    /// a blank entry being none, or says which entry is no alias.
    pub fn save_ssh_aliases(&mut self, entries: &[String]) -> Result<(), AliasRefusal> {
        let Some(IntegrationsSheet::SshAliases(sheet)) = &mut self.sheet else {
            return Ok(());
        };
        let mut aliases: Vec<String> = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let Some(alias) = forge_host_name(entry).filter(|alias| !alias.contains(':')) else {
                let refusal = AliasRefusal {
                    index,
                    reason: format!(
                        "{entry:?} isn't an SSH alias — use a host name from your SSH config, \
                         with no user, port or path"
                    ),
                };
                sheet.refusal = Some(refusal.clone());
                return Err(refusal);
            };
            if !aliases.contains(&alias) {
                aliases.push(alias);
            }
        }
        let host = sheet.host.clone();
        sheet.refusal = None;
        sheet.saving = true;
        let Some(diagnostics) = self.host(&host) else {
            return Ok(());
        };
        let config = ForgeHostConfig {
            ssh_aliases: aliases,
            ..diagnostics.config
        };
        self.busy.insert(host.clone(), HostBusy::Saving);
        self.asks.push(ForgeAsk::PutHost { host, config });
        Ok(())
    }

    /// Takes in what the Server answered.
    pub fn take_answer(&mut self, answer: ForgeAnswer) {
        match answer {
            ForgeAnswer::Administration(result) => {
                self.reading = false;
                match result {
                    Ok(administration) => {
                        self.administration = Some(*administration);
                        self.read_failure = None;
                    }
                    Err(failure) => self.read_failure = Some(failure),
                }
            }
            ForgeAnswer::Host { ask, result } => self.take_host(ask, result),
            ForgeAnswer::TokenChecked { ask, result } => {
                let ForgeAsk::CheckToken { host, token } = ask else {
                    return;
                };
                let now = self.now();
                let Some(IntegrationsSheet::Token(sheet)) = &mut self.sheet else {
                    return;
                };
                // A check of a token since typed over says nothing of the
                // one there now.
                if sheet.host != host || sheet.draft != token {
                    return;
                }
                sheet.check = match result {
                    Ok(check) => TokenCheck::Valid { login: check.login },
                    Err(failure) => TokenCheck::Invalid {
                        message: token_refusal(&failure, &host, now),
                    },
                };
            }
            ForgeAnswer::Removed { ask, result } => self.take_removal(ask, result),
            ForgeAnswer::Status { origin, result } => {
                self.remotes.insert(
                    origin,
                    match result {
                        Ok(status) => RemoteForgeStatus::Read(status),
                        Err(failure) => RemoteForgeStatus::Failed(failure),
                    },
                );
            }
        }
    }

    fn take_host(
        &mut self,
        ask: ForgeAsk,
        result: Result<Box<ForgeHostDiagnostics>, ForgeFailure>,
    ) {
        let host = match &ask {
            ForgeAsk::Recheck { host }
            | ForgeAsk::PutHost { host, .. }
            | ForgeAsk::SaveToken { host, .. } => host.clone(),
            _ => return,
        };
        self.busy.remove(&host);
        let adding = matches!(
            (&ask, &self.sheet),
            (
                ForgeAsk::PutHost { .. },
                Some(IntegrationsSheet::AddHost(_))
            )
        );
        match result {
            Ok(diagnostics) => {
                self.store(*diagnostics.clone());
                let mut close = false;
                match (&ask, &mut self.sheet) {
                    (ForgeAsk::SaveToken { .. }, Some(IntegrationsSheet::Token(sheet)))
                        if sheet.host == host =>
                    {
                        close = true;
                        self.notice = Some(IntegrationsNotice {
                            text: match &diagnostics.status.viewer_login {
                                Some(login) => {
                                    format!("Saved a token for {host} — signed in as @{login}")
                                }
                                None => format!("Saved a token for {host}"),
                            },
                            role: StatusRole::Success,
                        });
                    }
                    (ForgeAsk::PutHost { .. }, _) if adding => {
                        close = true;
                        self.selection = Some(IntegrationsRow::Host(host.clone()));
                        self.in_host = true;
                        self.item = None;
                        self.notice = Some(IntegrationsNotice {
                            text: format!("Added {host}"),
                            role: StatusRole::Success,
                        });
                    }
                    (
                        ForgeAsk::PutHost { .. },
                        Some(
                            IntegrationsSheet::PreferredUser(PreferredUserSheet {
                                host: edited,
                                ..
                            })
                            | IntegrationsSheet::SshAliases(SshAliasesSheet { host: edited, .. }),
                        ),
                    ) if *edited == host => close = true,
                    _ => {}
                }
                if close {
                    self.sheet = None;
                }
            }
            Err(failure) => {
                let now = self.now();
                let words = failure.words(Some(&host), now);
                match (&ask, &mut self.sheet) {
                    (ForgeAsk::SaveToken { .. }, Some(IntegrationsSheet::Token(sheet)))
                        if sheet.host == host =>
                    {
                        sheet.saving = false;
                        sheet.check = TokenCheck::Invalid {
                            message: token_refusal(&failure, &host, now),
                        };
                    }
                    (ForgeAsk::PutHost { .. }, Some(IntegrationsSheet::AddHost(sheet))) => {
                        sheet.adding = false;
                        sheet.failure = Some(format!("Couldn't add {host}: {words}"));
                    }
                    (ForgeAsk::PutHost { .. }, Some(IntegrationsSheet::PreferredUser(sheet)))
                        if sheet.host == host =>
                    {
                        sheet.saving = false;
                        sheet.failure = Some(format!("Couldn't save: {words}"));
                    }
                    (ForgeAsk::PutHost { .. }, Some(IntegrationsSheet::SshAliases(sheet)))
                        if sheet.host == host =>
                    {
                        sheet.saving = false;
                        sheet.refusal = Some(AliasRefusal {
                            index: 0,
                            reason: format!("Couldn't save: {words}"),
                        });
                    }
                    (ForgeAsk::Recheck { .. }, _) => {
                        self.notice = Some(IntegrationsNotice {
                            text: format!("Couldn't re-check {host}: {words}"),
                            role: StatusRole::Error,
                        });
                    }
                    _ => {
                        self.notice = Some(IntegrationsNotice {
                            text: format!("Couldn't change {host}: {words}"),
                            role: StatusRole::Error,
                        });
                    }
                }
            }
        }
    }

    fn take_removal(&mut self, ask: ForgeAsk, result: Result<(), ForgeFailure>) {
        let (host, token) = match &ask {
            ForgeAsk::RemoveHost { host } => (host.clone(), false),
            ForgeAsk::RemoveToken { host } => (host.clone(), true),
            _ => return,
        };
        self.busy.remove(&host);
        match result {
            Ok(()) => {
                if token {
                    if let Some(IntegrationsSheet::Token(sheet)) = &self.sheet
                        && sheet.host == host
                    {
                        self.sheet = None;
                    }
                    self.notice = Some(IntegrationsNotice {
                        text: format!("Removed the saved token for {host}"),
                        role: StatusRole::Success,
                    });
                } else {
                    if self.selection == Some(IntegrationsRow::Host(host.clone())) {
                        self.selection = None;
                        self.in_host = false;
                    }
                    if let Some(administration) = &mut self.administration {
                        administration
                            .hosts
                            .retain(|diagnostics| diagnostics.status.host != host);
                    }
                    self.notice = Some(IntegrationsNotice {
                        text: format!("Removed {host}"),
                        role: StatusRole::Success,
                    });
                }
                // What else the removal changed — a host `gh` still knows
                // listed again, a sign-in falling back to `gh` — is read
                // afresh.
                self.read();
            }
            Err(failure) => {
                let words = failure.words(Some(&host), self.now());
                if let Some(IntegrationsSheet::Token(sheet)) = &mut self.sheet
                    && token
                    && sheet.host == host
                {
                    sheet.removing = false;
                    sheet.failure = Some(format!("Couldn't remove the token: {words}"));
                    return;
                }
                self.notice = Some(IntegrationsNotice {
                    text: if token {
                        format!("Couldn't remove the token for {host}: {words}")
                    } else {
                        format!("Couldn't remove {host}: {words}")
                    },
                    role: StatusRole::Error,
                });
            }
        }
    }

    /// Puts `diagnostics` in the place of the host they are of, or adds it.
    fn store(&mut self, diagnostics: ForgeHostDiagnostics) {
        let administration = self.administration.get_or_insert_with(Default::default);
        match administration
            .hosts
            .iter_mut()
            .find(|held| held.status.host == diagnostics.status.host)
        {
            Some(held) => *held = diagnostics,
            None => administration.hosts.push(diagnostics),
        }
    }

    /// Asks `origin`'s Server how its hosts stand, redacted as a Peer may
    /// read them.
    pub fn read_status(&mut self, origin: Outlook) {
        if matches!(self.remotes.get(&origin), Some(RemoteForgeStatus::Reading)) {
            return;
        }
        self.remotes
            .insert(origin.clone(), RemoteForgeStatus::Reading);
        self.asks.push(ForgeAsk::Status { origin });
    }

    /// What `origin`'s Server last said of its hosts.
    pub fn status(&self, origin: &Outlook) -> Option<&RemoteForgeStatus> {
        self.remotes.get(origin)
    }

    /// Why `host` on `origin`'s Server cannot be used as its standing was
    /// last read at `now`, where it cannot: the kind the centralized
    /// guidance words for any surface reaching it.
    pub fn status_problem(
        &self,
        origin: &Outlook,
        host: &str,
        now: SessionTimestamp,
    ) -> Option<ForgeErrorKind> {
        let Some(RemoteForgeStatus::Read(status)) = self.remotes.get(origin) else {
            return None;
        };
        let Some(standing) = status.hosts.iter().find(|standing| standing.host == host) else {
            return Some(ForgeErrorKind::NotConfigured);
        };
        standing_problem(standing, now)
    }
}

/// Why a host whose standing is `standing` cannot be used at `now`, where it
/// cannot.
pub fn standing_problem(
    standing: &ForgeHostStatus,
    now: SessionTimestamp,
) -> Option<ForgeErrorKind> {
    if !standing.enabled {
        return Some(ForgeErrorKind::HostDisabled);
    }
    if !standing.authenticated {
        return Some(ForgeErrorKind::NotConfigured);
    }
    standing
        .rate_limited_until
        .filter(|until| until.0 > now.0)
        .map(|until| ForgeErrorKind::RateLimited {
            retry_at: Some(until),
            secondary: false,
        })
}

const BARE_HOST: &str = "Enter a host name, like ghe.example.com, with no scheme or path";

/// Why `draft` is no host to add, where it is not: blank says nothing yet.
fn add_host_refusal(draft: &str, administration: Option<&ForgeAdministration>) -> Option<String> {
    if draft.trim().is_empty() {
        return None;
    }
    let Some(host) = forge_host_name(draft) else {
        return Some(BARE_HOST.to_owned());
    };
    let listed = host == GITHUB_DOT_COM
        || administration.is_some_and(|administration| {
            administration
                .hosts
                .iter()
                .any(|diagnostics| diagnostics.status.host == host)
        });
    listed.then(|| format!("{host} is already listed"))
}

/// What a token's refusal by `host` reads as in its subview.
fn token_refusal(failure: &ForgeFailure, host: &str, now: SessionTimestamp) -> String {
    match failure.kind {
        Some(ForgeErrorKind::Unauthenticated) => {
            format!(
                "{host} didn't accept this token — check it was copied whole and hasn't expired"
            )
        }
        Some(ForgeErrorKind::Forbidden) => {
            format!("{host} accepted this token but won't let it read your account")
        }
        _ => failure.words(Some(host), now),
    }
}

/// A host nothing has been read of yet.
fn unread(host: &str) -> ForgeHostDiagnostics {
    ForgeHostDiagnostics {
        status: ForgeHostStatus {
            kind: ForgeKind::GitHub,
            host: host.to_owned(),
            enabled: true,
            authenticated: false,
            viewer_login: None,
            rate_limited_until: None,
        },
        configured: false,
        config: ForgeHostConfig::default(),
        auth_source: None,
        environment_variable: None,
        saved_token: None,
        problem: None,
    }
}
