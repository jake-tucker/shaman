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
//! the token is never shown, never echoed back in an answer, and wiped once
//! the subview closes.
//!
//! A host is configured from what the Server last said of it. Until the
//! Server has answered — or where its read failed — `github.com` is listed
//! all the same, but nothing it is configured by may be changed, since
//! changing it would put a configuration the model never read over the one
//! the Server keeps.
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
//! Whatever presents a countdown tells the model the time through
//! [`IntegrationsSettings::tick`] before drawing, and draws again at
//! [`IntegrationsSettings::countdown_changes_at`], the next moment what it
//! shows reads differently.

use std::collections::{BTreeMap, HashMap};

use shaman_protocol::{
    ForgeAdministration, ForgeAuthSource, ForgeErrorKind, ForgeHostConfig, ForgeHostDiagnostics,
    ForgeHostStatus, ForgeKind, ForgeSavedToken, ForgeStatus, ForgeStorageTier, ForgeTokenCheck,
    Outlook, SessionTimestamp, forge_host_name,
};
use zeroize::Zeroizing;

use crate::{
    forge_guidance::{ErrorGuidance, GITHUB_DOT_COM, GuidanceContext, countdown_changes_at},
    status::StatusRole,
};

#[cfg(test)]
mod tests;

/// What heads the hosts the tab lists.
pub const GITHUB_HOSTS_HEADING: &str = "GitHub hosts";
/// The row at the foot of the hosts that adds one.
pub const ADD_GITHUB_HOST: &str = "+ Add GitHub host…";
/// What the subview adding a host is called.
pub const ADD_GITHUB_HOST_TITLE: &str = "Add GitHub host";
/// What the tab is called where a subview names the way back to it.
pub const INTEGRATIONS: &str = "Integrations";
/// The way back from a host a narrow panel drilled into.
pub const BACK_TO_GITHUB_HOSTS: &str = "← GitHub hosts";
/// What the token subview is called.
pub const PERSONAL_ACCESS_TOKEN: &str = "Personal access token";
/// What the preferred `gh` user is called, as an item and a subview.
pub const PREFERRED_GH_USER: &str = "Preferred gh user";
/// What a host's SSH aliases are called, as an item, a subview and the list
/// editor they are edited in.
pub const SSH_ALIASES: &str = "SSH aliases";
/// What anything read and not yet answered says meanwhile.
pub const CHECKING: &str = "Checking…";
/// What anything being saved says meanwhile.
pub const SAVING: &str = "Saving…";
/// Which scopes a token is told to carry.
pub const TOKEN_SCOPES: &str = "Use a fine-grained token with read and write access to contents, \
                                issues and pull requests, or a classic token with the repo and \
                                read:org scopes";
/// What the subview adding a host says of which to add.
pub const ADD_GITHUB_HOST_ABOUT: &str = "Add a GitHub Enterprise host this machine reaches — a \
                                         *.ghe.com host or your own server — by its name. \
                                         github.com needs no adding.";
/// What the preferred `gh` user's subview says it is.
pub const PREFERRED_GH_USER_ABOUT: &str = "The account gh is asked for a token of, where it's \
                                           signed in to this host as more than one. Leave it \
                                           empty for gh's active account.";
/// What the SSH aliases' subview says they are.
pub const SSH_ALIASES_ABOUT: &str = "The SSH host aliases a remote may name this host by, as your \
                                     SSH config's Host entries name them.";
/// What an emptied preferred user reads as, and leaves `gh` to choose.
pub const NO_PREFERRED_USER: &str = "gh's active account";
/// The first `gh` that lists its accounts as JSON, so Shaman finds every
/// host it is signed in to.
pub const GH_LISTS_ACCOUNTS_FROM: &str = "2.81.0";

/// Room enough for any token typed, so typing one never moves it and leaves
/// a copy behind.
const TOKEN_CAPACITY: usize = 256;

/// A personal access token as the reader typed it: never shown, never
/// logged, and wiped from memory once dropped.
#[derive(Clone, Eq, PartialEq)]
pub struct TokenText(Zeroizing<String>);

impl Default for TokenText {
    fn default() -> Self {
        Self(Zeroizing::new(String::with_capacity(TOKEN_CAPACITY)))
    }
}

impl std::fmt::Debug for TokenText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TokenText(<redacted>)")
    }
}

impl TokenText {
    pub fn new(text: &str) -> Self {
        let mut token = Self::default();
        token.push(text);
        token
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

    fn push(&mut self, text: &str) {
        if self.0.len() + text.len() > self.0.capacity() {
            // Grown into a buffer of its own, the old one wiped as it goes.
            let mut grown = Zeroizing::new(String::with_capacity(
                (self.0.len() + text.len()).max(TOKEN_CAPACITY) * 2,
            ));
            grown.push_str(&self.0);
            self.0 = grown;
        }
        self.0.push_str(text);
    }

    fn pop(&mut self) -> bool {
        self.0.pop().is_some()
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
    /// `POST /v1/forge/hosts/{host}/token/check`, the `check`th since the
    /// model began, which its answer is matched to.
    CheckToken {
        host: String,
        token: TokenText,
        check: u64,
    },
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

/// Which of the asks answered with a host's diagnostics an answer is to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostAct {
    /// [`ForgeAsk::Recheck`].
    Recheck,
    /// [`ForgeAsk::PutHost`].
    Put,
    /// [`ForgeAsk::SaveToken`].
    SaveToken,
}

/// Which removal an answer is to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Removal {
    /// [`ForgeAsk::RemoveHost`].
    Host,
    /// [`ForgeAsk::RemoveToken`].
    Token,
}

/// What an ask came to, carried back by the runtime. No answer carries the
/// token an ask did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ForgeAnswer {
    /// What [`ForgeAsk::Administration`] read.
    Administration(Result<Box<ForgeAdministration>, ForgeFailure>),
    /// What `act` left `host` standing as.
    Host {
        host: String,
        act: HostAct,
        result: Result<Box<ForgeHostDiagnostics>, ForgeFailure>,
    },
    /// Whom the token of [`ForgeAsk::CheckToken`] number `check` speaks for
    /// on `host`.
    TokenChecked {
        host: String,
        check: u64,
        result: Result<ForgeTokenCheck, ForgeFailure>,
    },
    /// What removing `host`, or its token, came to.
    Removed {
        host: String,
        removal: Removal,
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
            Self::Checking => CHECKING,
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

/// What this machine's own credential store is called where people meet it,
/// as a badge names the store a saved token is kept in. Integrations are
/// administered of this machine's Server alone, so the Client's platform is
/// the Server's.
#[cfg(target_os = "macos")]
pub const CREDENTIAL_STORE: &str = "Keychain";
#[cfg(target_os = "windows")]
pub const CREDENTIAL_STORE: &str = "Credential Manager";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const CREDENTIAL_STORE: &str = "Keyring";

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
                format!("Settings token ({CREDENTIAL_STORE})")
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
    /// Whether the Server has said how it stands, rather than the model
    /// listing it ahead of any answer. Only a host read is configured.
    pub read: bool,
    /// Neither `github.com` nor found by Shaman for itself, so removing it
    /// takes it away, and it may be removed.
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
            Self::Rechecking => CHECKING,
            Self::Saving => SAVING,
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
    /// What it stands at, where it stands at anything.
    pub value: Option<ItemValue>,
    /// Whether focus stands on it.
    pub focused: bool,
    /// What confirming it asks, where it was asked once and asks again.
    pub confirming: Option<String>,
}

/// What one of the focused host's items stands at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ItemValue {
    /// What is set, or under way, as it reads: a name the user chose is
    /// spelled as they spelled it.
    Held(String),
    /// Nothing is set, and these words say what that leaves it to.
    Unset(&'static str),
    /// It holds a list, and nothing is in it.
    Empty,
}

impl ItemValue {
    /// The value in words, as it reads within a line.
    pub fn words(&self) -> &str {
        match self {
            Self::Held(value) => value,
            Self::Unset(words) => words,
            Self::Empty => "none",
        }
    }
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
        let title = self.title();
        match self.host() {
            Some(host) => format!("← {INTEGRATIONS} / {host} / {title}"),
            None => format!("← {INTEGRATIONS} / {title}"),
        }
    }

    /// The host it is of, where it is of one already listed.
    pub fn host(&self) -> Option<&str> {
        match self {
            Self::Token(sheet) => Some(&sheet.host),
            Self::AddHost(_) => None,
            Self::PreferredUser(sheet) => Some(&sheet.host),
            Self::SshAliases(sheet) => Some(&sheet.host),
        }
    }

    /// What it is called.
    pub const fn title(&self) -> &'static str {
        match self {
            Self::Token(_) => PERSONAL_ACCESS_TOKEN,
            Self::AddHost(_) => ADD_GITHUB_HOST_TITLE,
            Self::PreferredUser(_) => PREFERRED_GH_USER,
            Self::SshAliases(_) => SSH_ALIASES,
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
    /// The `check`th check asked, not yet answered.
    Checking { check: u64 },
    /// The host says it speaks for `login`.
    Valid { login: String },
    /// The host refused it, or could not be asked.
    Invalid { message: String },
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
    /// The host asked to be added and not yet answered, by its name as the
    /// Server keeps it.
    pub adding: Option<String>,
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
    /// The entry refused, where one was.
    pub refusal: Option<AliasRefusal>,
    /// Why the Server did not save the aliases, where it did not.
    pub failure: Option<String>,
}

/// Why SSH aliases handed over to be saved were not.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AliasesRefused {
    /// One entry is no alias.
    Entry(AliasRefusal),
    /// None may be saved now, whatever the entries: the host is gone, or
    /// another change to it is under way.
    Unsaved(String),
}

impl AliasesRefused {
    pub fn reason(&self) -> &str {
        match self {
            Self::Entry(refusal) => &refusal.reason,
            Self::Unsaved(why) => why,
        }
    }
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
    /// How many token checks have been asked, which numbers the next.
    checks: u64,
    /// What each host was answered as — or that it was removed — since the
    /// read under way began, which that read, begun before, says nothing
    /// newer of.
    answered_since_read: BTreeMap<String, Option<ForgeHostDiagnostics>>,
    /// Whether something changed since the read under way began that its
    /// answer cannot be patched for, so it is read again once answered.
    reread: bool,
    /// When the model was last told the time, which failures and
    /// countdowns are worded at.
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

    /// The run carrying out what was asked ended, and with it every answer
    /// still owed: nothing is under way any longer, and whatever a subview
    /// held goes, as on [`Self::leave`]. What was read stays.
    pub fn note_run_ended(&mut self) {
        self.leave();
        self.asks.clear();
        self.reading = false;
        self.reread = false;
        self.answered_since_read.clear();
        self.busy.clear();
        self.remotes
            .retain(|_, status| *status != RemoteForgeStatus::Reading);
    }

    /// Reads every host again: at once, or, where a read is under way and
    /// may have begun before what prompted this one, once it is answered.
    pub fn read(&mut self) {
        if self.reading {
            self.reread = true;
            return;
        }
        self.reading = true;
        self.answered_since_read.clear();
        self.asks.push(ForgeAsk::Administration);
    }

    /// Tells the model the time, which failures and countdowns are worded
    /// at: a Client tells it before drawing, and wakes to draw again at
    /// [`Self::countdown_changes_at`].
    pub fn tick(&mut self, now: SessionTimestamp) {
        self.now = now.0;
    }

    /// The next moment the countdown shown with the focused host — its rate
    /// limit running down — reads differently, where one is shown: the only
    /// moment a Client need draw the tab again of its own accord. Nothing is
    /// shown of the host while a subview stands in its place.
    pub fn countdown_changes_at(&self) -> Option<SessionTimestamp> {
        if self.sheet.is_some() {
            return None;
        }
        let IntegrationsRow::Host(host) = self.selection() else {
            return None;
        };
        let Some(ForgeErrorKind::RateLimited {
            retry_at: Some(retry_at),
            ..
        }) = self.read_host(&host)?.problem
        else {
            return None;
        };
        countdown_changes_at(retry_at, self.now())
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

    /// What the Server last said of `host`, where it said anything.
    fn read_host(&self, host: &str) -> Option<&ForgeHostDiagnostics> {
        self.administration
            .as_ref()?
            .hosts
            .iter()
            .find(|diagnostics| diagnostics.status.host == host)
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
        let read = self.read_host(&host).is_some();
        let busy = self.busy.get(&host).copied();
        // Listed before anything was answered, a host is being checked;
        // once the Server answered, one it left out is as unsigned as any.
        let answered = self.administration.is_some() || self.read_failure.is_some();
        let standing = if !answered || busy == Some(HostBusy::Rechecking) {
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
            read,
            custom: read && !diagnostics.discovered,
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

    /// Moves focus onto `row` of the host list, with the keys, as pointing
    /// at it does, answering whether it is listed.
    pub fn select(&mut self, row: IntegrationsRow) -> bool {
        if !self.rows().contains(&row) {
            return false;
        }
        self.focus_row(row);
        self.in_host = false;
        // Pointing at the host list, even at the row a removal was asked
        // of, takes the keys off that removal.
        self.armed = None;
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
        let held = |value: &str| ItemValue::Held(value.to_owned());
        self.offered(&host)
            .into_iter()
            .map(|item| {
                let (label, value) = match item {
                    HostItem::Enabled => (
                        "Enabled",
                        Some(held(if host.enabled { "on" } else { "off" })),
                    ),
                    HostItem::Recheck => (
                        "Re-check",
                        (host.busy == Some(HostBusy::Rechecking))
                            .then(|| held(HostBusy::Rechecking.label())),
                    ),
                    HostItem::Token => (
                        if host.saved_token.is_some() {
                            "Replace token…"
                        } else {
                            "Set token…"
                        },
                        host.saved_token.as_ref().map(|saved| held(&saved.hint)),
                    ),
                    HostItem::PreferredUser => (
                        PREFERRED_GH_USER,
                        Some(match &host.preferred_user {
                            Some(user) => held(user),
                            None => ItemValue::Unset(NO_PREFERRED_USER),
                        }),
                    ),
                    HostItem::SshAliases => (
                        SSH_ALIASES,
                        Some(if host.ssh_aliases.is_empty() {
                            ItemValue::Empty
                        } else {
                            ItemValue::Held(host.ssh_aliases.join(", "))
                        }),
                    ),
                    HostItem::RemoveHost => (
                        "Remove host",
                        (host.busy == Some(HostBusy::RemovingHost))
                            .then(|| held(HostBusy::RemovingHost.label())),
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

    /// What may be done with `host`: until the Server has said how it
    /// stands, nothing it is configured by, only a re-check and its token.
    fn offered(&self, host: &HostReading) -> Vec<HostItem> {
        if !host.read {
            return vec![HostItem::Recheck, HostItem::Token];
        }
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

    /// Turns `host` on or off, once the Server has said how it is
    /// configured: its configuration is put back whole, enablement flipped.
    pub fn toggle_enabled(&mut self, host: &str) {
        if self.busy.contains_key(host) {
            return;
        }
        let Some(diagnostics) = self.read_host(host) else {
            return;
        };
        let config = ForgeHostConfig {
            enabled: !diagnostics.status.enabled,
            ..diagnostics.config.clone()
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

    /// Opens the subview adding a host, focus staying on the row it stands
    /// on until one is added.
    pub fn open_add_host(&mut self) {
        self.armed = None;
        self.notice = None;
        self.sheet = Some(IntegrationsSheet::AddHost(AddHostSheet::default()));
    }

    fn open_preferred_user(&mut self, host: &str) {
        let Some(diagnostics) = self.read_host(host) else {
            return;
        };
        let draft = diagnostics
            .config
            .preferred_user
            .clone()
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
        let Some(diagnostics) = self.read_host(host) else {
            return Activated::Nothing;
        };
        let entries = diagnostics.config.ssh_aliases.clone();
        self.notice = None;
        self.sheet = Some(IntegrationsSheet::SshAliases(SshAliasesSheet {
            host: host.to_owned(),
            saving: false,
            refusal: None,
            failure: None,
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
        let text = typed(text);
        if text.is_empty() {
            return;
        }
        match &mut self.sheet {
            Some(IntegrationsSheet::Token(sheet)) if sheet.focus == TokenFocus::Input => {
                sheet.draft.push(&text);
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

    /// Takes `text` as the whole of what the subview's field holds, as a
    /// Client whose field edits its text itself hands it over on each edit.
    /// The same text again changes nothing.
    pub fn set_draft(&mut self, text: &str) {
        let text = typed(text);
        match &mut self.sheet {
            Some(IntegrationsSheet::Token(sheet)) if sheet.draft.expose() != text.as_str() => {
                sheet.draft = TokenText::new(&text);
                sheet.check = TokenCheck::Unchecked;
                sheet.failure = None;
            }
            Some(IntegrationsSheet::AddHost(sheet)) if sheet.draft != *text => {
                sheet.draft.clone_from(&text);
                sheet.failure = None;
                sheet.refusal = add_host_refusal(&sheet.draft, self.administration.as_ref());
            }
            Some(IntegrationsSheet::PreferredUser(sheet)) if sheet.draft != *text => {
                sheet.draft.clone_from(&text);
                sheet.failure = None;
            }
            _ => {}
        }
    }

    /// Takes the last character off the subview's field.
    pub fn delete_backward(&mut self) {
        match &mut self.sheet {
            Some(IntegrationsSheet::Token(sheet)) if sheet.focus == TokenFocus::Input => {
                if sheet.draft.pop() {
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
        let saved = self.offers_token_removal();
        if let Some(IntegrationsSheet::Token(sheet)) = &mut self.sheet {
            sheet.remove_armed = false;
            sheet.focus = match sheet.focus {
                TokenFocus::Input if saved => TokenFocus::Remove,
                _ => TokenFocus::Input,
            };
        }
    }

    /// Puts the token subview's focus on `focus`, as pointing at it does:
    /// removing the token saved only where one is. Moving takes back a
    /// removal asked but not confirmed.
    pub fn focus_token(&mut self, focus: TokenFocus) {
        if focus == TokenFocus::Remove && !self.offers_token_removal() {
            return;
        }
        if let Some(IntegrationsSheet::Token(sheet)) = &mut self.sheet
            && sheet.focus != focus
        {
            sheet.remove_armed = false;
            sheet.focus = focus;
        }
    }

    /// Whether the token subview offers removing a saved token.
    pub fn offers_token_removal(&self) -> bool {
        let Some(IntegrationsSheet::Token(sheet)) = &self.sheet else {
            return false;
        };
        self.read_host(&sheet.host)
            .is_some_and(|host| host.saved_token.is_some())
    }

    /// Carries out what the subview's focus stands on: checks the token
    /// typed, then saves it once the host takes it, or removes the saved one
    /// once confirmed; adds the host named; saves the preferred user.
    pub fn submit(&mut self) {
        match self.sheet.take() {
            Some(IntegrationsSheet::Token(sheet)) => self.submit_token(sheet),
            Some(IntegrationsSheet::AddHost(sheet)) => self.submit_add_host(sheet),
            Some(IntegrationsSheet::PreferredUser(sheet)) => self.submit_preferred_user(sheet),
            sheet @ (Some(IntegrationsSheet::SshAliases(_)) | None) => self.sheet = sheet,
        }
    }

    fn submit_token(&mut self, mut sheet: TokenSheet) {
        match sheet.focus {
            TokenFocus::Remove if sheet.removing => {}
            TokenFocus::Remove if !sheet.remove_armed => sheet.remove_armed = true,
            TokenFocus::Remove => {
                sheet.remove_armed = false;
                if let Err(why) = self.free(&sheet.host) {
                    sheet.failure = Some(why);
                    self.sheet = Some(IntegrationsSheet::Token(sheet));
                    return;
                }
                sheet.removing = true;
                sheet.failure = None;
                self.busy
                    .insert(sheet.host.clone(), HostBusy::RemovingToken);
                self.asks.push(ForgeAsk::RemoveToken {
                    host: sheet.host.clone(),
                });
            }
            TokenFocus::Input if sheet.draft.is_empty() || sheet.saving => {}
            TokenFocus::Input => match sheet.check {
                TokenCheck::Checking { .. } => {}
                TokenCheck::Valid { .. } => {
                    if let Err(why) = self.free(&sheet.host) {
                        sheet.failure = Some(why);
                        self.sheet = Some(IntegrationsSheet::Token(sheet));
                        return;
                    }
                    sheet.saving = true;
                    sheet.failure = None;
                    self.busy.insert(sheet.host.clone(), HostBusy::Saving);
                    self.asks.push(ForgeAsk::SaveToken {
                        host: sheet.host.clone(),
                        token: sheet.draft.clone(),
                    });
                }
                TokenCheck::Unchecked | TokenCheck::Invalid { .. } => {
                    self.checks += 1;
                    sheet.check = TokenCheck::Checking { check: self.checks };
                    self.asks.push(ForgeAsk::CheckToken {
                        host: sheet.host.clone(),
                        token: sheet.draft.clone(),
                        check: self.checks,
                    });
                }
            },
        }
        self.sheet = Some(IntegrationsSheet::Token(sheet));
    }

    fn submit_add_host(&mut self, mut sheet: AddHostSheet) {
        if sheet.adding.is_none() {
            let refusal = add_host_refusal(&sheet.draft, self.administration.as_ref());
            match forge_host_name(&sheet.draft).filter(|_| refusal.is_none()) {
                Some(host) => {
                    sheet.adding = Some(host.clone());
                    sheet.failure = None;
                    self.busy.insert(host.clone(), HostBusy::Saving);
                    self.asks.push(ForgeAsk::PutHost {
                        host,
                        config: ForgeHostConfig::default(),
                    });
                }
                None => sheet.refusal = refusal.or_else(|| Some(BARE_HOST.to_owned())),
            }
        }
        self.sheet = Some(IntegrationsSheet::AddHost(sheet));
    }

    fn submit_preferred_user(&mut self, mut sheet: PreferredUserSheet) {
        if !sheet.saving {
            let user = sheet.draft.trim();
            let user = (!user.is_empty()).then(|| user.to_owned());
            match self.config_to_put(&sheet.host) {
                Ok(config) => {
                    sheet.saving = true;
                    sheet.failure = None;
                    let host = sheet.host.clone();
                    self.put_host(
                        &host,
                        ForgeHostConfig {
                            preferred_user: user,
                            ..config
                        },
                    );
                }
                Err(why) => sheet.failure = Some(why),
            }
        }
        self.sheet = Some(IntegrationsSheet::PreferredUser(sheet));
    }

    /// Why nothing more may be asked of `host` now, where nothing may: one
    /// change to a host is under way at a time, so no answer can be taken
    /// for another's.
    fn free(&self, host: &str) -> Result<(), String> {
        if self.busy.contains_key(host) {
            return Err(format!(
                "Another change to {host} isn't finished yet — try again once it is"
            ));
        }
        Ok(())
    }

    /// Takes `host` off what is under way, where `done` is what was: the
    /// answer to one change never settles another.
    fn settle(&mut self, host: &str, done: HostBusy) {
        if self.busy.get(host) == Some(&done) {
            self.busy.remove(host);
        }
    }

    /// The configuration a change to `host` is made from — the latest the
    /// Server answered — or why none may be made now: the host is gone, or
    /// another change to it is not yet answered, and a change made from
    /// the configuration before that one would undo it.
    fn config_to_put(&self, host: &str) -> Result<ForgeHostConfig, String> {
        self.free(host)?;
        self.read_host(host)
            .map(|diagnostics| diagnostics.config.clone())
            .ok_or_else(|| format!("{host} is no longer listed, so this can't be saved"))
    }

    /// Saves `entries` as the SSH aliases of the host the subview edits,
    /// a blank entry being none, or says why not: which entry is no alias,
    /// or why none may be saved now.
    pub fn save_ssh_aliases(&mut self, entries: &[String]) -> Result<(), AliasesRefused> {
        let Some(IntegrationsSheet::SshAliases(sheet)) = &self.sheet else {
            return Ok(());
        };
        let host = sheet.host.clone();
        let mut aliases: Vec<String> = Vec::new();
        let mut refused = None;
        for (index, entry) in entries.iter().enumerate() {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            match ssh_alias(entry) {
                Ok(alias) if !aliases.contains(&alias) => aliases.push(alias),
                Ok(_) => {}
                Err(reason) => {
                    refused = Some(AliasRefusal { index, reason });
                    break;
                }
            }
        }
        let config = self.config_to_put(&host);
        let Some(IntegrationsSheet::SshAliases(sheet)) = &mut self.sheet else {
            return Ok(());
        };
        if sheet.saving {
            return Ok(());
        }
        // Whatever was said of the last save is no longer so.
        sheet.failure = None;
        if let Some(refusal) = refused {
            sheet.refusal = Some(refusal.clone());
            return Err(AliasesRefused::Entry(refusal));
        }
        sheet.refusal = None;
        let config = config.map_err(AliasesRefused::Unsaved)?;
        sheet.saving = true;
        self.put_host(
            &host,
            ForgeHostConfig {
                ssh_aliases: aliases,
                ..config
            },
        );
        Ok(())
    }

    /// Takes in what the Server answered.
    pub fn take_answer(&mut self, answer: ForgeAnswer) {
        match answer {
            ForgeAnswer::Administration(result) => {
                self.reading = false;
                match result {
                    Ok(mut administration) => {
                        // A host answered since this read began is as that
                        // answer says, not as the read found it before.
                        for (host, answered) in std::mem::take(&mut self.answered_since_read) {
                            administration
                                .hosts
                                .retain(|diagnostics| diagnostics.status.host != host);
                            administration.hosts.extend(answered);
                        }
                        self.administration = Some(*administration);
                        self.read_failure = None;
                    }
                    Err(failure) => self.read_failure = Some(failure),
                }
                if std::mem::take(&mut self.reread) {
                    self.read();
                }
            }
            ForgeAnswer::Host { host, act, result } => self.take_host(host, act, result),
            ForgeAnswer::TokenChecked {
                host,
                check,
                result,
            } => {
                let now = self.now();
                let Some(IntegrationsSheet::Token(sheet)) = &mut self.sheet else {
                    return;
                };
                // A check of a token since typed over says nothing of the
                // one there now.
                if sheet.host != host || sheet.check != (TokenCheck::Checking { check }) {
                    return;
                }
                sheet.check = match result {
                    Ok(check) => TokenCheck::Valid { login: check.login },
                    Err(failure) => TokenCheck::Invalid {
                        message: token_refusal(&failure, &host, now),
                    },
                };
            }
            ForgeAnswer::Removed {
                host,
                removal,
                result,
            } => self.take_removal(host, removal, result),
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

    /// Whether the subview standing is the one waiting on `act` of `host`.
    fn sheet_awaits(&self, host: &str, act: HostAct) -> bool {
        match &self.sheet {
            Some(IntegrationsSheet::Token(sheet)) => {
                act == HostAct::SaveToken && sheet.saving && sheet.host == host
            }
            Some(IntegrationsSheet::PreferredUser(PreferredUserSheet {
                host: edited,
                saving,
                ..
            }))
            | Some(IntegrationsSheet::SshAliases(SshAliasesSheet {
                host: edited,
                saving,
                ..
            })) => act == HostAct::Put && *saving && edited == host,
            // Only the answer to the host the subview asked to add is its
            // own: a change to another host answered meanwhile is not.
            Some(IntegrationsSheet::AddHost(sheet)) => {
                act == HostAct::Put && sheet.adding.as_deref() == Some(host)
            }
            None => false,
        }
    }

    fn take_host(
        &mut self,
        host: String,
        act: HostAct,
        result: Result<Box<ForgeHostDiagnostics>, ForgeFailure>,
    ) {
        self.settle(
            &host,
            match act {
                HostAct::Recheck => HostBusy::Rechecking,
                HostAct::Put | HostAct::SaveToken => HostBusy::Saving,
            },
        );
        let now = self.now();
        let own_sheet = self.sheet_awaits(&host, act);
        match result {
            Ok(diagnostics) => {
                let login = diagnostics.status.viewer_login.clone();
                if self.reading {
                    self.answered_since_read
                        .insert(host.clone(), Some(*diagnostics.clone()));
                }
                self.store(*diagnostics);
                match (&self.sheet, own_sheet) {
                    (Some(IntegrationsSheet::AddHost(_)), true) => {
                        self.selection = Some(IntegrationsRow::Host(host.clone()));
                        self.in_host = true;
                        self.item = None;
                        self.notice = Some(IntegrationsNotice {
                            text: format!("Added {host}"),
                            role: StatusRole::Success,
                        });
                    }
                    (Some(IntegrationsSheet::Token(_)), true) => {
                        self.notice = Some(IntegrationsNotice {
                            text: match login {
                                Some(login) => {
                                    format!("Saved a token for {host} — signed in as @{login}")
                                }
                                None => format!("Saved a token for {host}"),
                            },
                            role: StatusRole::Success,
                        });
                    }
                    _ => {}
                }
                if own_sheet {
                    self.sheet = None;
                }
            }
            Err(failure) => {
                let words = failure.words(Some(&host), now);
                match self.sheet.as_mut().filter(|_| own_sheet) {
                    Some(IntegrationsSheet::Token(sheet)) => {
                        sheet.saving = false;
                        sheet.check = TokenCheck::Invalid {
                            message: token_refusal(&failure, &host, now),
                        };
                    }
                    Some(IntegrationsSheet::AddHost(sheet)) => {
                        sheet.adding = None;
                        sheet.failure = Some(format!("Couldn't add {host}: {words}"));
                    }
                    Some(IntegrationsSheet::PreferredUser(sheet)) => {
                        sheet.saving = false;
                        sheet.failure = Some(format!("Couldn't save: {words}"));
                    }
                    Some(IntegrationsSheet::SshAliases(sheet)) => {
                        sheet.saving = false;
                        sheet.failure = Some(format!("Couldn't save: {words}"));
                    }
                    None => {
                        self.notice = Some(IntegrationsNotice {
                            text: match act {
                                HostAct::Recheck => format!("Couldn't re-check {host}: {words}"),
                                HostAct::Put | HostAct::SaveToken => {
                                    format!("Couldn't change {host}: {words}")
                                }
                            },
                            role: StatusRole::Error,
                        });
                    }
                }
            }
        }
    }

    fn take_removal(&mut self, host: String, removal: Removal, result: Result<(), ForgeFailure>) {
        self.settle(
            &host,
            match removal {
                Removal::Host => HostBusy::RemovingHost,
                Removal::Token => HostBusy::RemovingToken,
            },
        );
        let own_sheet = removal == Removal::Token
            && matches!(
                &self.sheet,
                Some(IntegrationsSheet::Token(sheet)) if sheet.host == host && sheet.removing
            );
        match result {
            Ok(()) => {
                match removal {
                    Removal::Token => {
                        if own_sheet {
                            self.sheet = None;
                        }
                        self.notice = Some(IntegrationsNotice {
                            text: format!("Removed the saved token for {host}"),
                            role: StatusRole::Success,
                        });
                    }
                    Removal::Host => {
                        if self.selection == Some(IntegrationsRow::Host(host.clone())) {
                            self.selection = None;
                            self.in_host = false;
                        }
                        if let Some(administration) = &mut self.administration {
                            administration
                                .hosts
                                .retain(|diagnostics| diagnostics.status.host != host);
                        }
                        if self.reading {
                            self.answered_since_read.insert(host.clone(), None);
                        }
                        self.notice = Some(IntegrationsNotice {
                            text: format!("Removed {host}"),
                            role: StatusRole::Success,
                        });
                    }
                }
                // What else the removal changed — a sign-in falling back to
                // `gh` — is read afresh.
                self.read();
            }
            Err(failure) => {
                let words = failure.words(Some(&host), self.now());
                if own_sheet && let Some(IntegrationsSheet::Token(sheet)) = &mut self.sheet {
                    sheet.removing = false;
                    sheet.failure = Some(format!("Couldn't remove the token: {words}"));
                    return;
                }
                self.notice = Some(IntegrationsNotice {
                    text: match removal {
                        Removal::Token => format!("Couldn't remove the token for {host}: {words}"),
                        Removal::Host => format!("Couldn't remove {host}: {words}"),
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

/// `text` as a subview's field takes it: a line break is no part of any.
/// Wiped once dropped, since it may be a token.
fn typed(text: &str) -> Zeroizing<String> {
    let mut typed = Zeroizing::new(String::with_capacity(text.len()));
    typed.extend(text.chars().filter(|character| !character.is_control()));
    typed
}

const BARE_HOST: &str = "Enter a host name, like ghe.example.com, with no scheme or path";

/// `entry` as the Server keeps an SSH alias, or why it is none: what a Client
/// whose editor takes one alias at a time judges it by as it is added.
pub fn ssh_alias(entry: &str) -> Result<String, String> {
    let entry = entry.trim();
    forge_host_name(entry)
        .filter(|alias| !alias.contains(':'))
        .ok_or_else(|| {
            format!(
                "{entry:?} isn't an SSH alias — use a host name from your SSH config, with no \
                 user, port or path"
            )
        })
}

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
        Some(ForgeErrorKind::Unauthenticated) => format!(
            "{host} didn't accept this token — check it was copied whole and hasn't expired"
        ),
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
        discovered: true,
        config: ForgeHostConfig::default(),
        auth_source: None,
        environment_variable: None,
        saved_token: None,
        problem: None,
    }
}
