//! What a reader is told when a Forge could not do what was asked, said one
//! way for every Client (ADR-0084, ADR-0109): each [`ForgeErrorKind`] turned
//! into a plain sentence, the act that fixes it where one is the reader's to
//! take here, and whether it stands in for what was asked or sits as a strip
//! above what is still worth reading.
//!
//! A Forge Host belongs to the Server reaching it, so the words depend on
//! whose it is. One on this machine's own Server is fixed from its
//! Integrations settings, which the guidance offers to open; one on a Remote
//! is fixed on the Remote, which the guidance names, since a Client never
//! edits a Remote's credentials.
//!
//! [`ErrorGuidance`] is the seam every error a Forge-backed surface shows
//! passes through: an Issue Tracker's own error kinds implement it beside
//! [`ForgeErrorKind`], deferring to it for whatever their Forge said, so no
//! surface words an error for itself.

use shaman_protocol::{ForgeErrorKind, IssueErrorKind, SessionTimestamp};

use crate::{commands::SemanticCommandId, status::StatusRole};

/// What the act fixing a Forge Host on this machine is called.
pub const OPEN_INTEGRATIONS_SETTINGS: &str = "Open Integrations settings";

/// What tells the reader their own data is shown while a Forge pauses.
pub const SHOWING_CACHED_DATA: &str = "Showing cached data";

/// What badges an issue read from outside every local Workspace, which may
/// be read and not changed.
pub const READ_ONLY_OUTSIDE_WORKSPACES: &str = "Read-only · outside local workspaces";

/// The Forge Host every GitHub user has, which needs no configuring.
pub const GITHUB_DOT_COM: &str = "github.com";

/// Whose Server reaches the Forge Host an error came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForgeOwner<'a> {
    /// This machine's own Server, whose Integrations settings fix it.
    ThisMachine,
    /// A Remote, by the name this Client knows it by.
    Remote(&'a str),
}

impl ForgeOwner<'_> {
    /// Where the host is, as a sentence ends: "on this machine", "on studio".
    fn on(self) -> String {
        match self {
            Self::ThisMachine => "on this machine".to_owned(),
            Self::Remote(name) => format!("on {name}"),
        }
    }
}

/// What an error is worded against.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuidanceContext<'a> {
    pub owner: ForgeOwner<'a>,
    /// The Forge Host the error came from, where known.
    pub host: Option<&'a str>,
    /// When the guidance is read, which a countdown counts from.
    pub now: SessionTimestamp,
    /// Whether the surface still holds what it last read, which it keeps
    /// showing beneath a strip rather than giving way to the error.
    pub cached: bool,
    /// What the Server said went wrong, where it said: read only where it
    /// tells the reader what to put right, which an error's kind cannot.
    pub said: Option<&'a str>,
}

impl<'a> GuidanceContext<'a> {
    /// An error from a host on this machine's own Server.
    pub fn local(host: Option<&'a str>, now: SessionTimestamp) -> Self {
        Self {
            owner: ForgeOwner::ThisMachine,
            host,
            now,
            cached: false,
            said: None,
        }
    }

    /// An error from a host on the Remote known as `remote`.
    pub fn remote(remote: &'a str, host: Option<&'a str>, now: SessionTimestamp) -> Self {
        Self {
            owner: ForgeOwner::Remote(remote),
            host,
            now,
            cached: false,
            said: None,
        }
    }

    /// The same, with what was last read still shown.
    pub fn with_cached(self, cached: bool) -> Self {
        Self { cached, ..self }
    }

    /// The same, the Server having said `message` of the error.
    pub fn with_said(self, message: &'a str) -> Self {
        Self {
            said: Some(message.trim()).filter(|said| !said.is_empty()),
            ..self
        }
    }

    /// How the Forge is named: plain "GitHub" for `github.com` or no host
    /// known, and "GitHub at <host>" for any other.
    fn forge(&self) -> String {
        match self.host {
            Some(host) if host != GITHUB_DOT_COM => format!("GitHub at {host}"),
            _ => "GitHub".to_owned(),
        }
    }
}

/// An act a reader may take from where the guidance is shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuidanceAction {
    /// Opens this machine's Settings on its Integrations.
    OpenIntegrationsSettings,
}

impl GuidanceAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::OpenIntegrationsSettings => OPEN_INTEGRATIONS_SETTINGS,
        }
    }

    /// The command carrying the act out, so a link, a key and a palette row
    /// invoke the same thing.
    pub const fn command(self) -> SemanticCommandId {
        match self {
            Self::OpenIntegrationsSettings => SemanticCommandId::SettingsIntegrationsOpen,
        }
    }
}

/// How guidance is shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuidancePresentation {
    /// In place of what was asked for, which there is nothing of to show.
    Blocking,
    /// As a strip above what is still shown, which stays readable.
    Strip,
    /// Within the control or form the reader was using, which stays as
    /// they left it.
    Inline,
    /// As a quiet badge beside what it is of, whose controls that would
    /// change it are withheld.
    Badge,
}

/// What a reader is told of an error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Guidance {
    /// The sentence, plain and in sentence case.
    pub message: String,
    pub role: StatusRole,
    pub presentation: GuidancePresentation,
    /// The act fixing it here, where it is the reader's to take.
    pub action: Option<GuidanceAction>,
    /// Another way to fix it, read after the action: "or run gh auth login".
    pub alternative: Option<String>,
    /// When what was paused resumes, where it does, so a Client draws the
    /// countdown again as it runs down.
    pub resumes_at: Option<SessionTimestamp>,
    /// What says the surface shows what it last read, where it does.
    pub cached_cue: Option<&'static str>,
}

impl Guidance {
    fn blocking(message: String, role: StatusRole) -> Self {
        Self {
            message,
            role,
            presentation: GuidancePresentation::Blocking,
            action: None,
            alternative: None,
            resumes_at: None,
            cached_cue: None,
        }
    }

    /// The same, shown as a strip above what was last read where there is
    /// any, saying so.
    fn over_cache(mut self, cached: bool) -> Self {
        if cached {
            self.presentation = GuidancePresentation::Strip;
            self.cached_cue = Some(SHOWING_CACHED_DATA);
        }
        self
    }
}

/// An error a Forge-backed surface shows, worded for its reader. Every error
/// kind such a surface may meet implements it, so each is worded once, here,
/// for every Client.
pub trait ErrorGuidance {
    fn guidance(&self, context: &GuidanceContext<'_>) -> Guidance;
}

impl ErrorGuidance for ForgeErrorKind {
    fn guidance(&self, context: &GuidanceContext<'_>) -> Guidance {
        let forge = context.forge();
        let on = context.owner.on();
        match *self {
            Self::NotConfigured | Self::Unauthenticated => {
                let said = if *self == Self::NotConfigured {
                    format!("{forge} isn't signed in {on}")
                } else {
                    format!(
                        "{forge} refused the sign-in {on} — it may have expired or been revoked"
                    )
                };
                match context.owner {
                    ForgeOwner::ThisMachine => Guidance {
                        action: Some(GuidanceAction::OpenIntegrationsSettings),
                        alternative: Some(gh_auth_login(context.host)),
                        ..Guidance::blocking(said, StatusRole::Warning)
                    },
                    // Whether a Remote has no sign-in or one GitHub refused,
                    // its reader fixes it the same way, on the Remote.
                    ForgeOwner::Remote(remote) => Guidance::blocking(
                        format!(
                            "{forge} isn't signed in {on} — sign in with gh or add a token in {remote}'s settings"
                        ),
                        StatusRole::Warning,
                    ),
                }
            }
            Self::HostDisabled => {
                let host = context.host.unwrap_or(GITHUB_DOT_COM);
                match context.owner {
                    ForgeOwner::ThisMachine => Guidance {
                        action: Some(GuidanceAction::OpenIntegrationsSettings),
                        ..Guidance::blocking(
                            format!("{host} is turned off {on}"),
                            StatusRole::Warning,
                        )
                    },
                    ForgeOwner::Remote(remote) => Guidance::blocking(
                        format!("{host} is turned off {on} — turn it on in {remote}'s settings"),
                        StatusRole::Warning,
                    ),
                }
            }
            Self::RateLimited {
                retry_at,
                secondary,
            } => {
                let place = match context.owner {
                    ForgeOwner::ThisMachine => String::new(),
                    ForgeOwner::Remote(_) => format!(" {on}"),
                };
                let when = match retry_at {
                    Some(at) if at.0 > context.now.0 => {
                        format!("in {}", countdown(at.0 - context.now.0))
                    }
                    Some(_) => "now".to_owned(),
                    None => "shortly".to_owned(),
                };
                let message = if secondary {
                    format!("{forge} secondary rate limit{place} — try again {when}")
                } else {
                    format!("{forge} rate limit reached{place} — resuming {when}")
                };
                Guidance {
                    presentation: GuidancePresentation::Strip,
                    resumes_at: retry_at,
                    cached_cue: context.cached.then_some(SHOWING_CACHED_DATA),
                    ..Guidance::blocking(message, StatusRole::Warning)
                }
            }
            Self::Forbidden => Guidance::blocking(
                format!("{forge} won't let the account signed in {on} do that"),
                StatusRole::Error,
            ),
            Self::NotFound => Guidance::blocking(
                format!(
                    "{forge} has nothing there, or doesn't show it to the account signed in {on}"
                ),
                StatusRole::Error,
            ),
            Self::UnsupportedHostFeature => Guidance::blocking(
                format!("{forge} doesn't offer this — an older GitHub Enterprise Server may not"),
                StatusRole::Error,
            ),
            Self::UpstreamUnavailable => Guidance::blocking(
                format!("{forge} isn't answering — try again shortly"),
                StatusRole::Error,
            )
            .over_cache(context.cached),
            Self::Unknown => Guidance::blocking(
                format!(
                    "{forge} couldn't do that, for a reason this app doesn't recognise — update \
                     Shaman on this machine"
                ),
                StatusRole::Error,
            )
            .over_cache(context.cached),
        }
    }
}

/// Why a change to something on a Forge was refused or cannot be made from
/// here, whatever surface it was made from: an issue tracker's own error
/// kinds name these through [`ErrorGuidance`], so every Client words them
/// alike.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MutationGuard {
    /// The issue is outside every local Workspace: it may be read, and not
    /// changed from here.
    ReadOnly,
    /// The Forge answered as though it made the change, and did not: the
    /// account may not change what was asked.
    SilentWriteRejected,
    /// The change needs the issue open, and it is closed.
    ReopenRequired,
    /// What is being edited holds formatting this Client cannot edit
    /// without losing it.
    UnsupportedRichTextEdit,
    /// More than one status the change could move to matches what was
    /// asked.
    AmbiguousTransition,
    /// What was asked cannot be done as it was filled in.
    InvalidInput,
    /// The comment's audience is not one the issue offers.
    AudienceNotAllowed,
}

impl MutationGuard {
    /// The guard an issue tracker's `error` names, where it names one rather
    /// than something its Forge said: what a surface reads to badge an issue
    /// or withhold a control as well as to word the refusal.
    pub const fn of_issue(error: &IssueErrorKind) -> Option<Self> {
        match error {
            IssueErrorKind::ReadOnly => Some(Self::ReadOnly),
            IssueErrorKind::SilentWriteRejected => Some(Self::SilentWriteRejected),
            IssueErrorKind::ReopenRequired => Some(Self::ReopenRequired),
            IssueErrorKind::UnsupportedRichTextEdit => Some(Self::UnsupportedRichTextEdit),
            IssueErrorKind::AmbiguousTransition { .. } => Some(Self::AmbiguousTransition),
            IssueErrorKind::InvalidInput => Some(Self::InvalidInput),
            IssueErrorKind::AudienceNotAllowed => Some(Self::AudienceNotAllowed),
            IssueErrorKind::NotConfigured
            | IssueErrorKind::HostDisabled
            | IssueErrorKind::Unauthenticated
            | IssueErrorKind::Forbidden
            | IssueErrorKind::RateLimited { .. }
            | IssueErrorKind::NotFound
            | IssueErrorKind::UnsupportedFeature
            | IssueErrorKind::UpstreamUnavailable
            | IssueErrorKind::Unknown => None,
        }
    }

    /// The badge a surface shows while the guard holds, where it shows one.
    pub const fn badge(self) -> Option<&'static str> {
        match self {
            Self::ReadOnly => Some(READ_ONLY_OUTSIDE_WORKSPACES),
            _ => None,
        }
    }
}

impl ErrorGuidance for MutationGuard {
    fn guidance(&self, context: &GuidanceContext<'_>) -> Guidance {
        let forge = context.forge();
        let (message, role, presentation) = match self {
            Self::ReadOnly => (
                "This issue is outside your local workspaces, so it can be read here but not changed"
                    .to_owned(),
                StatusRole::Info,
                GuidancePresentation::Badge,
            ),
            Self::SilentWriteRejected => (
                format!(
                    "{forge} didn't make the change — the account signed in {} may not change this",
                    context.owner.on()
                ),
                StatusRole::Error,
                GuidancePresentation::Inline,
            ),
            Self::ReopenRequired => (
                "Reopen the issue before changing this".to_owned(),
                StatusRole::Warning,
                GuidancePresentation::Inline,
            ),
            Self::UnsupportedRichTextEdit => (
                format!(
                    "This has formatting that can't be edited here without losing it — edit it on {forge} instead"
                ),
                StatusRole::Warning,
                GuidancePresentation::Inline,
            ),
            Self::AmbiguousTransition => (
                "More than one status matches — choose which one to move it to".to_owned(),
                StatusRole::Warning,
                GuidancePresentation::Inline,
            ),
            Self::InvalidInput => (
                // Only the Server knows what about it: a title left out, a
                // status the issue does not offer.
                context.said.map_or_else(
                    || {
                        format!(
                            "{forge} can't take this as it is — check what's filled in and try again"
                        )
                    },
                    sentence,
                ),
                StatusRole::Warning,
                GuidancePresentation::Inline,
            ),
            Self::AudienceNotAllowed => (
                "Comments on this issue can't be written for that audience — choose another"
                    .to_owned(),
                StatusRole::Warning,
                GuidancePresentation::Inline,
            ),
        };
        Guidance {
            presentation,
            ..Guidance::blocking(message, role)
        }
    }
}

/// An issue tracker's error, worded as the guard it names or, where it only
/// passes on what its Forge said, as the Forge's own.
impl ErrorGuidance for IssueErrorKind {
    fn guidance(&self, context: &GuidanceContext<'_>) -> Guidance {
        if let Some(guard) = MutationGuard::of_issue(self) {
            return guard.guidance(context);
        }
        let forge = match *self {
            Self::NotConfigured => ForgeErrorKind::NotConfigured,
            Self::HostDisabled => ForgeErrorKind::HostDisabled,
            Self::Unauthenticated => ForgeErrorKind::Unauthenticated,
            Self::Forbidden => ForgeErrorKind::Forbidden,
            Self::RateLimited {
                retry_at,
                secondary,
            } => ForgeErrorKind::RateLimited {
                retry_at,
                secondary,
            },
            Self::NotFound => ForgeErrorKind::NotFound,
            Self::UnsupportedFeature => ForgeErrorKind::UnsupportedHostFeature,
            Self::UpstreamUnavailable => ForgeErrorKind::UpstreamUnavailable,
            // Every guard was worded above, so what is left is a kind this
            // build does not know.
            _ => ForgeErrorKind::Unknown,
        };
        forge.guidance(context)
    }
}

/// What a Server said of an error, begun as a sentence is.
fn sentence(said: &str) -> String {
    let mut characters = said.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// The command that signs `gh` in to `host`, as another way to fix a host
/// on this machine.
fn gh_auth_login(host: Option<&str>) -> String {
    match host {
        Some(host) if host != GITHUB_DOT_COM => format!("or run gh auth login --hostname {host}"),
        _ => "or run gh auth login".to_owned(),
    }
}

/// How long is left of a wait, at the coarsest precision that still says
/// something, rounded up so it never reads as over before it is: `45s`,
/// `4m`, `1h 5m`.
pub fn countdown(remaining_ms: u64) -> String {
    let seconds = remaining_ms.div_ceil(1_000).max(1);
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds.div_ceil(60);
    if minutes < 60 {
        return format!("{minutes}m");
    }
    match minutes % 60 {
        0 => format!("{}h", minutes / 60),
        rest => format!("{}h {rest}m", minutes / 60),
    }
}

/// The next moment a [`countdown`] to `resumes_at` read at `now` reads
/// differently — `resumes_at` itself at the last — or none once it has come:
/// the only moment a Client showing one need draw it again of its own accord.
pub fn countdown_changes_at(
    resumes_at: SessionTimestamp,
    now: SessionTimestamp,
) -> Option<SessionTimestamp> {
    let remaining = resumes_at.0.checked_sub(now.0).filter(|left| *left > 0)?;
    // As `countdown` words it: whole seconds rounded up, then whole minutes
    // past the first.
    let seconds = remaining.div_ceil(1_000);
    let left_when_changed = match seconds {
        61.. => (seconds.div_ceil(60) - 1) * 60,
        60 => 59,
        _ => seconds - 1,
    };
    Some(SessionTimestamp(resumes_at.0 - left_when_changed * 1_000))
}

#[cfg(test)]
mod tests;
