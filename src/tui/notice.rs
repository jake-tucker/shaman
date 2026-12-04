//! The Notice the Application carries when startup found configuration
//! problems, or when something the reader asked of the Client itself failed.
//!
//! The server hands every client the startup diagnostics on the
//! effective-settings snapshot, each one already naming its file, its key path,
//! and why the value was ignored. The Log keeps all of that; a Notice keeps
//! only what a reader needs to know something went wrong and where to look —
//! so it collapses the whole set into one line: the loudest failures first,
//! whole files ahead of single keys, the keys merely counted, and a pointer to
//! the Log for the rest. A failed paste says why in a Notice of its own, as
//! does a draft whose Attachment labels were demoted to plain text.
//!
//! A Config Document that an outside edit has taken ahead of what is in force
//! says so apart from all that, naming each key: nothing went wrong, and the
//! edit takes effect at the next start. Which keys those are is its identity,
//! so dismissing it holds until another key joins them.
//!
//! A Relay coming to need a login raises a Notice too. Nothing of a Relay
//! reaches the Log (ADR-0008), so that Notice points at where its reader logs
//! in instead.
//!
//! A Remote newer than this Client sending a change it does not know says so
//! once for each Remote, quietly: nothing went wrong and there is nothing to
//! do here, but some of what that Remote moves may not show (ADR-0078).
//!
//! The Client's own Server answering as a new instance this Client did not
//! ask for says that it restarted and that work in progress was stopped,
//! once for each instance, in the shared model's words.
//!
//! How the Client's own Server's identity key stands raises the shared
//! model's identity Notices here too, in its words (ADR-0096): Serving that
//! could not start for want of the key, a key the hardware refused for good,
//! and a software-backed key hardware could keep instead. Each points at
//! `/serve`, where its reader acts on it, rather than at the Log, in the
//! spec's own words — "… — open /serve to resolve." — and goes once the
//! model withdraws it. Put away as any Notice is, it stays away for the run
//! alone: only `/serve`'s own key has the Server keep the software-backed
//! key's Notice dismissed for good.
//!
//! An update that failed and was rolled back says so once, on the one Client
//! the Server gives its Notice to; an update merely available or ready is
//! never a Notice, but the footer's quiet indicator.

use std::cell::Cell;
use std::path::Path;

use uuid::Uuid;

use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use shaman_client_model::notice::{ModelNotice, NoticeSeverity};

use crate::{
    protocol::{SettingsDiagnostic, SettingsDiagnosticSeverity, ShortCodeState},
    shown_text::shown,
    theme::{Theme, ThemeDiagnostic},
};

use super::{clipboard::PasteId, serve_overlay::attempt_said, slots::truncate_to_width};

/// Leads the Notice so severity reads before the words do.
const ERROR_GLYPH: &str = "×";
const WARNING_GLYPH: &str = "!";
/// Leads a Notice that only informs, which asks nothing of its reader.
const INFORMATION_GLYPH: &str = "i";

/// Where the diagnostics the Notice had no room for live.
const LOG_POINTER: &str = "see the log";

/// Where a reader told a Relay needs a login goes to log in there.
pub(super) const RELAY_LOGIN_POINTER: &str = "/relay to log in";

/// Where a reader told a short code is dead goes for a new one.
const NEW_CODE_POINTER: &str = "/serve for a new one";

/// Where the Notice of an offer to pair back has its reader answer it.
const ANSWER_OFFER_POINTER: &str = "/connect to answer";

/// What the Application has to say, and whether the reader has seen it. The
/// identity of a dismissed Notice keeps that condition from returning without
/// suppressing a distinct runtime problem.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct ApplicationNotice {
    showing: Option<Notice>,
    /// Conditions whose Notice the reader already saw and dismissed. This is
    /// cumulative so A, then B, cannot make A new again.
    dismissed: Vec<NoticeIdentity>,
    settings_diagnostics: Vec<SettingsDiagnostic>,
    theme_diagnostics: Vec<ThemeDiagnostic>,
    /// How many times a draft's Attachment labels have been demoted, which
    /// tells each demotion's Notice apart from the last.
    demotions: u64,
    /// How many installs from the ACP Registry failed unseen so far.
    install_failures: u64,
}

impl ApplicationNotice {
    pub(super) fn showing(&self) -> Option<&Notice> {
        self.showing.as_ref()
    }

    /// What the latest effective-settings snapshot found wrong with the Config
    /// Documents, each diagnostic whole, for a surface detailing the Setting
    /// one of them names.
    pub(super) fn settings_diagnostics(&self) -> &[SettingsDiagnostic] {
        &self.settings_diagnostics
    }

    /// Takes what a freshly received effective-settings snapshot found at
    /// startup. The same startup Notice stays dismissed.
    pub(super) fn receive(&mut self, diagnostics: &[SettingsDiagnostic]) {
        self.settings_diagnostics = diagnostics.to_vec();
        self.refresh_diagnostics();
    }

    /// Replaces the result of the Client's latest scan of its own Theme
    /// directory. A repaired file disappears from the Notice, while a newly
    /// broken file can still speak after an earlier one was dismissed.
    pub(super) fn receive_theme_diagnostics(&mut self, diagnostics: Vec<ThemeDiagnostic>) {
        self.theme_diagnostics = diagnostics;
        self.refresh_diagnostics();
    }

    /// Reports a valid open Setting whose runtime value names no available
    /// Theme. The pin remains valid configuration; only this Client's
    /// resolution falls back for the run.
    pub(super) fn receive_theme_fallback(&mut self, name: &str) {
        self.raise(
            NoticeIdentity::ThemeFallback(name.to_owned()),
            SettingsDiagnosticSeverity::Warning,
            format!("Theme {name:?} was not found; using System"),
        );
    }

    /// Reports why a paste inserted nothing. Each paste is its own condition,
    /// so dismissing one failure never silences the next.
    pub(super) fn receive_paste_failure(
        &mut self,
        paste: PasteId,
        failure: PasteFailure,
        summary: String,
    ) {
        self.raise(
            NoticeIdentity::PasteFailed { paste, failure },
            SettingsDiagnosticSeverity::Error,
            summary,
        );
    }

    /// Reports the Attachments, named as the reader knows them, whose labels
    /// a draft now carries as plain text, and why. Each demotion is its own
    /// condition, so dismissing one never silences the next.
    pub(super) fn receive_demoted_attachments(
        &mut self,
        names: &[&str],
        demotion: AttachmentDemotion,
    ) {
        if names.is_empty() {
            return;
        }
        self.demotions += 1;
        self.raise(
            NoticeIdentity::AttachmentsDemoted(self.demotions),
            SettingsDiagnosticSeverity::Warning,
            demotion.summary(names),
        );
    }

    /// Reports that the Relay at `address` has come to need a login, in
    /// `lapse`. Each lapse is its own condition, so a Relay that needs a
    /// login again after it was logged in at is said to anew.
    pub(super) fn receive_relay_login_needed(&mut self, address: &str, lapse: Uuid) {
        self.raise(
            NoticeIdentity::RelayLoginNeeded {
                address: address.to_owned(),
                lapse,
            },
            SettingsDiagnosticSeverity::Warning,
            format!("Login needed at {address}"),
        );
    }

    /// Reports that an attempt used up the short code numbered `serial`. Each
    /// code is its own condition, and it says so whichever Client's reader
    /// issued it, since an attempt they did not make is worth their seeing.
    pub(super) fn receive_short_code_burned(&mut self, serial: u64, state: ShortCodeState) {
        let Some(attempt) = attempt_said(state) else {
            return;
        };
        self.raise(
            NoticeIdentity::ShortCodeBurned(serial),
            SettingsDiagnosticSeverity::Warning,
            format!("{attempt}; short code dead"),
        );
    }

    /// Reports that the Peer named `peer` offered to be reached, by the offer
    /// `id`, which this Client was given the Notice of. Each is said once.
    pub(super) fn receive_pair_back_offered(&mut self, id: Uuid, peer: &str) {
        self.raise(
            NoticeIdentity::PairBackOffered(id),
            SettingsDiagnosticSeverity::Warning,
            format!("{} offers to be reached from this machine", shown(peer, 40)),
        );
    }

    /// Reports that the Remote named `remote` sent a change this Client does
    /// not know, being newer than it. It is said once for each Remote: once
    /// raised it is neither raised again while it shows nor after it is
    /// dismissed, however many more such changes that Remote sends.
    /// Reports that installing `provider` from the ACP Registry failed after
    /// the browser that asked for it closed, so no one saw it there,
    /// `failure` saying so whole. Each is its own condition.
    pub(super) fn receive_install_failure(&mut self, provider: &str, failure: &str) {
        self.install_failures += 1;
        self.raise(
            NoticeIdentity::InstallFailed(self.install_failures),
            SettingsDiagnosticSeverity::Error,
            // The failure's words lead with what failed ("Couldn't install
            // it."), so the reason after them keeps the room it had alone.
            format!("{}: {}", shown(provider, 40), shown(failure, 110)),
        );
    }

    pub(super) fn receive_newer_remote(&mut self, remote: &str) {
        self.raise(
            NoticeIdentity::NewerRemote(remote.to_owned()),
            SettingsDiagnosticSeverity::Warning,
            format!(
                "{} runs a newer Shaman; some things may not show",
                shown(remote, 40)
            ),
        );
    }

    /// Reports that an update failed and was rolled back, in the rollback
    /// `notice`, whose Notice the Server gave this Client: which versions, in
    /// the shared model's words, and that the update's log says why — which
    /// log `/update` names.
    pub(super) fn receive_update_rolled_back(
        &mut self,
        notice: &crate::protocol::update::RollbackNotice,
    ) {
        self.raise(
            NoticeIdentity::UpdateRolledBack(notice.id),
            SettingsDiagnosticSeverity::Error,
            format!(
                "{} · {LOG_POINTER}",
                shaman_client_model::update::rollback_notice_text(notice),
            ),
        );
    }

    /// Reports that the Client's own Server answered as `instance`, a new
    /// instance this Client did not ask for, which stopped whatever was at
    /// work. Each instance is its own condition.
    pub(super) fn receive_server_restarted(&mut self, instance: Uuid) {
        self.raise(
            NoticeIdentity::ServerRestarted(instance),
            SettingsDiagnosticSeverity::Warning,
            shaman_client_model::connection::SERVER_RESTARTED.to_owned(),
        );
    }

    /// Takes the shared model's `active` Notices of the Client's own Server's
    /// identity key: each raised where the reader has not dismissed it, and
    /// each the model no longer holds taken back, drawn or not, since what
    /// it said no longer holds — another Client's reader dismissed it for
    /// good, say.
    pub(super) fn receive_identity_notices(&mut self, active: &[ModelNotice]) {
        let identity_notices = active
            .iter()
            .filter_map(|notice| Some((notice, notice.identity.identity_words()?)))
            .collect::<Vec<_>>();
        if let Some(notice) = self.showing.as_mut() {
            notice.parts.retain(|part| {
                part.identities.iter().all(|identity| match identity {
                    NoticeIdentity::Identity { identity, .. } => identity_notices
                        .iter()
                        .any(|(notice, _)| &notice.identity == identity),
                    _ => true,
                })
            });
            if notice.parts.is_empty() {
                self.showing = None;
            }
        }
        for (notice, words) in identity_notices {
            self.raise(
                NoticeIdentity::Identity {
                    identity: notice.identity.clone(),
                    act: words.act,
                },
                match notice.severity {
                    NoticeSeverity::Error => SettingsDiagnosticSeverity::Error,
                    NoticeSeverity::Warning | NoticeSeverity::Info => {
                        SettingsDiagnosticSeverity::Warning
                    }
                },
                words.summary.to_owned(),
            );
        }
    }

    /// Takes back the Notice of each offer `ended` says no longer stands,
    /// where no frame has drawn it yet: an offer gone before its reader could
    /// see it is nothing to tell them.
    pub(super) fn withdraw_unshown_pair_back_offered(&mut self, ended: impl Fn(Uuid) -> bool) {
        let Some(notice) = self.showing.as_mut() else {
            return;
        };
        if notice.shown.get() {
            return;
        }
        notice.parts.retain(|part| {
            !part.identities.iter().any(
                |identity| matches!(identity, NoticeIdentity::PairBackOffered(id) if ended(*id)),
            )
        });
        if notice.parts.is_empty() {
            self.showing = None;
        }
    }

    /// Takes back the Notice of each Relay coming to need a login in a lapse
    /// `ended` says is over, where no frame has drawn it yet: a lapse that
    /// ended before its reader could see it is nothing to tell them. One
    /// drawn stands until the reader dismisses it, as any Notice does.
    pub(super) fn withdraw_unshown_relay_login_needed(
        &mut self,
        ended: impl Fn(&str, Uuid) -> bool,
    ) {
        let Some(notice) = self.showing.as_mut() else {
            return;
        };
        if notice.shown.get() {
            return;
        }
        notice.parts.retain(|part| {
            !part.identities.iter().any(|identity| {
                matches!(
                    identity,
                    NoticeIdentity::RelayLoginNeeded { address, lapse } if ended(address, *lapse)
                )
            })
        });
        if notice.parts.is_empty() {
            self.showing = None;
        }
    }

    /// Raises a runtime condition's Notice, joining any Notice already
    /// showing, unless the reader already dismissed that very condition.
    fn raise(
        &mut self,
        identity: NoticeIdentity,
        severity: SettingsDiagnosticSeverity,
        summary: String,
    ) {
        if self.dismissed.contains(&identity) {
            return;
        }
        let part = NoticePart {
            identities: vec![identity],
            severity,
            summary,
        };
        match self.showing.as_mut() {
            Some(notice) => {
                if notice.holds(&part.identities[0]) {
                    return;
                }
                notice.parts.push(part);
                notice.shown.set(false);
            }
            None => {
                self.showing = Some(Notice {
                    parts: vec![part],
                    shown: Cell::new(false),
                });
            }
        }
    }

    /// Takes the Notice away on the reader's first interaction with it, and
    /// reports whether there was one to take. Dismissal is recorded only once
    /// a Notice was actually showing, so interacting before the snapshot lands
    /// cannot suppress one the reader never got.
    pub(super) fn dismiss(&mut self) -> bool {
        let Some(notice) = self.showing.as_ref() else {
            return false;
        };
        if !notice.shown.get() {
            return false;
        }
        for identity in notice.identities() {
            if !self.dismissed.contains(identity) {
                self.dismissed.push(identity.clone());
            }
        }
        self.showing = None;
        true
    }

    /// The part saying which keys a Config Document has come to differ on, unless
    /// the reader already dismissed those very keys.
    fn part_for_at_next_start(&self, diagnostics: &[&SettingsDiagnostic]) -> Option<NoticePart> {
        let first = diagnostics.first()?;
        let keys = diagnostics
            .iter()
            .filter_map(|diagnostic| diagnostic.key.clone())
            .collect::<Vec<_>>();
        let summary = format!(
            "{} differs on {}; takes effect at the next start",
            file_name(&NoticeDiagnostic::from(*first)),
            keys.join(", ")
        );
        let identity = NoticeIdentity::DocumentDiffers(keys);
        (!self.dismissed.contains(&identity)).then(|| NoticePart {
            identities: vec![identity],
            severity: SettingsDiagnosticSeverity::Warning,
            summary,
        })
    }

    fn refresh_diagnostics(&mut self) {
        let mut diagnostics = Vec::new();
        let mut identities = Vec::new();
        let (at_next_start, found): (Vec<_>, Vec<_>) = self
            .settings_diagnostics
            .iter()
            .partition(|diagnostic| diagnostic.severity == SettingsDiagnosticSeverity::AtNextStart);
        if !found.is_empty() && !self.dismissed.contains(&NoticeIdentity::StartupDiagnostics) {
            diagnostics.extend(found.into_iter().map(NoticeDiagnostic::from));
            identities.push(NoticeIdentity::StartupDiagnostics);
        }
        for diagnostic in &self.theme_diagnostics {
            let identity = NoticeIdentity::ThemeFile(diagnostic.clone());
            if self.dismissed.contains(&identity) {
                continue;
            }
            diagnostics.push(NoticeDiagnostic::from(diagnostic));
            identities.push(identity);
        }
        // Only what the diagnostics say is replaced: a runtime condition the
        // Notice carries — a failed paste, a Relay needing a login — stands
        // until the reader dismisses it, whatever another Client's Setting
        // change pushes meanwhile.
        let (before, shown) = self.showing.take().map_or_else(Default::default, |notice| {
            (notice.parts, notice.shown.get())
        });
        let parts = NoticePart::for_diagnostics(&diagnostics, identities)
            .into_iter()
            .chain(self.part_for_at_next_start(&at_next_start))
            .chain(before.iter().filter(|part| part.is_runtime()).cloned())
            .collect::<Vec<_>>();
        if parts.is_empty() {
            return;
        }
        self.showing = Some(Notice {
            shown: Cell::new(shown && parts == before),
            parts,
        });
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum NoticeIdentity {
    StartupDiagnostics,
    /// A Config Document differs from what is in force on these keys.
    DocumentDiffers(Vec<String>),
    ThemeFile(ThemeDiagnostic),
    ThemeFallback(String),
    PasteFailed {
        paste: PasteId,
        failure: PasteFailure,
    },
    AttachmentsDemoted(u64),
    /// The Relay at `address` came to need a login, in `lapse`.
    RelayLoginNeeded {
        address: String,
        lapse: Uuid,
    },
    /// An attempt used up the short code so numbered.
    ShortCodeBurned(u64),
    /// A Peer offered to be reached, by this offer.
    PairBackOffered(Uuid),
    /// The Remote so named is newer than this Client, and sent a change it
    /// does not know.
    NewerRemote(String),
    /// The Client's own Server answered as this instance, which this Client
    /// did not ask for.
    ServerRestarted(Uuid),
    /// An install from the ACP Registry failed after the browser that asked
    /// for it closed, the failures so far numbering this.
    InstallFailed(u64),
    /// The shared model's Notice of the Client's own Server's identity key,
    /// and what its reader does about it at `/serve`.
    Identity {
        identity: shaman_client_model::notice::NoticeIdentity,
        act: &'static str,
    },
    /// An update was rolled back, in the rollback so named, whose Notice the
    /// Server gave this Client.
    UpdateRolledBack(Uuid),
}

impl NoticeIdentity {
    /// Whether this is a condition of the run, which stands until the
    /// reader dismisses it, rather than what loading configuration found.
    fn is_runtime(&self) -> bool {
        !matches!(
            self,
            Self::StartupDiagnostics | Self::DocumentDiffers(_) | Self::ThemeFile(_)
        )
    }
}

/// Why a draft's Attachment labels were demoted to plain text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AttachmentDemotion {
    /// The Server the draft goes to no longer stores them: a Prompt recalled
    /// from history bound them, and they were reclaimed since.
    NoLongerStored,
    /// They were pasted to the Server the Outlook has since turned away from.
    LeftBehind,
}

impl AttachmentDemotion {
    /// The Notice's words for `names`, as in `Image 1 is no longer on the
    /// Server; its label stays as text`.
    fn summary(self, names: &[&str]) -> String {
        let one = names.len() == 1;
        let names = match names {
            [only] => (*only).to_owned(),
            [first, second] => format!("{first} and {second}"),
            [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
            [] => String::new(),
        };
        let what = match (self, one) {
            (Self::NoLongerStored, true) => "is no longer on the server",
            (Self::NoLongerStored, false) => "are no longer on the server",
            (Self::LeftBehind, true) => "is on another server",
            (Self::LeftBehind, false) => "are on another server",
        };
        let labels = if one {
            "its label stays"
        } else {
            "their labels stay"
        };
        format!("{names} {what}; {labels} as text")
    }
}

/// Why a paste from the clipboard inserted nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PasteFailure {
    /// The clipboard could not be read.
    Unreadable,
    /// The image is larger than one Attachment may be.
    TooLarge,
    /// The image is in a format that cannot be attached.
    UnsupportedFormat,
    /// The draft already binds as many Attachments as a Prompt may carry.
    TooMany,
    /// The Provider the draft goes to takes no images.
    ImagesRefused,
    /// The Server refused the upload, or could not be reached for it.
    Refused,
}

#[derive(Clone, Copy)]
struct NoticeDiagnostic<'a> {
    severity: SettingsDiagnosticSeverity,
    file: &'a Path,
    key: Option<&'a str>,
    message: &'a str,
}

impl<'a> From<&'a SettingsDiagnostic> for NoticeDiagnostic<'a> {
    fn from(diagnostic: &'a SettingsDiagnostic) -> Self {
        Self {
            severity: diagnostic.severity,
            file: &diagnostic.file,
            key: diagnostic.key.as_deref(),
            message: &diagnostic.message,
        }
    }
}

impl<'a> From<&'a ThemeDiagnostic> for NoticeDiagnostic<'a> {
    fn from(diagnostic: &'a ThemeDiagnostic) -> Self {
        Self {
            severity: SettingsDiagnosticSeverity::Error,
            file: &diagnostic.file,
            key: None,
            message: &diagnostic.message,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Notice {
    /// What it says: the diagnostics' part first, where there is one, then
    /// each runtime condition in the order raised.
    parts: Vec<NoticePart>,
    shown: Cell<bool>,
}

/// One condition's part of a Notice: what it says and how loudly — or,
/// for the diagnostics, all of theirs in one.
#[derive(Clone, Debug, Eq, PartialEq)]
struct NoticePart {
    identities: Vec<NoticeIdentity>,
    severity: SettingsDiagnosticSeverity,
    summary: String,
}

impl NoticePart {
    /// What its reader does at `/serve` about it, where it is the Notice of
    /// the Client's own Server's identity key.
    fn identity_act(&self) -> Option<&'static str> {
        self.identities.iter().find_map(|identity| match identity {
            NoticeIdentity::Identity { act, .. } => Some(*act),
            _ => None,
        })
    }

    fn is_runtime(&self) -> bool {
        self.identities.iter().all(NoticeIdentity::is_runtime)
    }

    /// The part a startup's diagnostics earn, or `None` when it found
    /// nothing to report.
    fn for_diagnostics(
        diagnostics: &[NoticeDiagnostic<'_>],
        identities: Vec<NoticeIdentity>,
    ) -> Option<Self> {
        // A whole Config Document being ignored is worded first and in full,
        // loudest severity leading; the keys ignored one at a time are worded
        // once, as a count.
        let mut documents = diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.key.is_none())
            .collect::<Vec<_>>();
        documents.sort_by_key(|diagnostic| {
            u8::from(diagnostic.severity == SettingsDiagnosticSeverity::Warning)
        });
        let mut clauses = documents
            .into_iter()
            .map(|diagnostic| format!("{} {}", file_name(diagnostic), headline(diagnostic.message)))
            .collect::<Vec<_>>();
        clauses.extend(ignored_keys_clause(diagnostics));
        if clauses.is_empty() {
            return None;
        }
        // The loudest problem the startup found is the one the reader has to
        // act on, so it sets the severity the whole Notice reads at.
        let any_error = diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == SettingsDiagnosticSeverity::Error);
        Some(Self {
            severity: if any_error {
                SettingsDiagnosticSeverity::Error
            } else {
                SettingsDiagnosticSeverity::Warning
            },
            summary: clauses.join("; "),
            identities,
        })
    }
}

impl Notice {
    fn identities(&self) -> impl Iterator<Item = &NoticeIdentity> {
        self.parts.iter().flat_map(|part| &part.identities)
    }

    fn holds(&self, identity: &NoticeIdentity) -> bool {
        self.identities().any(|held| held == identity)
    }

    /// The loudest condition the Notice carries sets the severity the whole
    /// Notice reads at.
    fn severity(&self) -> SettingsDiagnosticSeverity {
        if self
            .parts
            .iter()
            .any(|part| part.severity == SettingsDiagnosticSeverity::Error)
        {
            SettingsDiagnosticSeverity::Error
        } else {
            SettingsDiagnosticSeverity::Warning
        }
    }

    /// Records that a frame carried this Notice. Input coalesced behind the
    /// event that created it cannot dismiss words that never reached screen.
    pub(super) fn mark_shown(&self) {
        self.shown.set(true);
    }

    /// The Notice's one line at the width it has. The glyph and the pointers
    /// are what the reader acts on, so a summary too long for the terminal is
    /// what gives way — never a pointer telling them where the rest of it is,
    /// or where to act on it.
    pub(super) fn text(&self, width: u16) -> String {
        let glyph = self.glyph();
        let pointers = self.pointers();
        if self.parts.iter().any(|part| part.identity_act().is_some()) {
            return self.text_pointing_at_serve(glyph, &pointers, width);
        }
        let reserved = glyph.width() + " ".width() + " · ".width() + pointers.width();
        let summary = self
            .parts
            .iter()
            .map(|part| part.summary.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let summary = truncate_to_width(&summary, usize::from(width).saturating_sub(reserved));
        match (summary.is_empty(), pointers.is_empty()) {
            (true, _) => format!("{glyph} {pointers}"),
            (false, true) => format!("{glyph} {summary}"),
            (false, false) => format!("{glyph} {summary} · {pointers}"),
        }
    }

    /// The line of a Notice carrying the Server's identity key, each part of
    /// which says where to act on it in its own sentence — "… — open /serve
    /// to resolve." — as the spec words it. Where the terminal is too narrow,
    /// what gives way is what each part says before that, from the last part
    /// back: never where to act.
    fn text_pointing_at_serve(&self, glyph: &str, pointers: &str, width: u16) -> String {
        let mut pieces = self
            .parts
            .iter()
            .map(|part| {
                let tail = part
                    .identity_act()
                    .map(|act| format!(" — open /serve to {act}."))
                    .unwrap_or_default();
                (part.summary.clone(), tail)
            })
            .collect::<Vec<_>>();
        let pointers_width = if pointers.is_empty() {
            0
        } else {
            " · ".width() + pointers.width()
        };
        let fixed = glyph.width()
            + " ".width()
            + pointers_width
            + pieces.iter().map(|(_, tail)| tail.width()).sum::<usize>()
            + "; ".width() * pieces.len().saturating_sub(1);
        let budget = usize::from(width).saturating_sub(fixed);
        let mut overflow = pieces
            .iter()
            .map(|(head, _)| head.width())
            .sum::<usize>()
            .saturating_sub(budget);
        for (head, _) in pieces.iter_mut().rev() {
            if overflow == 0 {
                break;
            }
            let had = head.width();
            *head = truncate_to_width(head, had.saturating_sub(overflow));
            overflow = overflow.saturating_sub(had - head.width());
        }
        let mut line = format!("{glyph} ");
        for (index, (head, tail)) in pieces.iter().enumerate() {
            if index > 0 {
                line.push_str(if line.ends_with('.') { " " } else { "; " });
            }
            line.push_str(head);
            line.push_str(tail);
        }
        if !pointers.is_empty() {
            line.push_str(" · ");
            line.push_str(pointers);
        }
        line
    }

    /// Whether everything the Notice says only informs its reader, asking
    /// nothing of them, so it reads quietly.
    fn only_informs(&self) -> bool {
        self.identities()
            .all(|identity| matches!(identity, NoticeIdentity::NewerRemote(_)))
    }

    /// The Relays this Notice says need a login, in the order it said so.
    pub(super) fn relays_needing_login(&self) -> Vec<&str> {
        self.identities()
            .filter_map(|identity| match identity {
                NoticeIdentity::RelayLoginNeeded { address, .. } => Some(address.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Where the Notice points its reader: at the Log for whatever it keeps
    /// the detail of, and at where to log in for a Relay needing a login. A
    /// part of the Server's identity key says where to act on it itself.
    fn pointers(&self) -> String {
        let logged = self.identities().any(|identity| {
            !matches!(
                identity,
                NoticeIdentity::RelayLoginNeeded { .. }
                    | NoticeIdentity::ShortCodeBurned(_)
                    | NoticeIdentity::PairBackOffered(_)
                    | NoticeIdentity::NewerRemote(_)
                    | NoticeIdentity::InstallFailed(_)
                    | NoticeIdentity::Identity { .. }
                    // It points at the update's own log, which `/update` names, not the Client's.
                    | NoticeIdentity::UpdateRolledBack(_)
            )
        });
        let relay = !self.relays_needing_login().is_empty();
        let code = self
            .identities()
            .any(|identity| matches!(identity, NoticeIdentity::ShortCodeBurned(_)));
        let offer = self
            .identities()
            .any(|identity| matches!(identity, NoticeIdentity::PairBackOffered(_)));
        [
            logged.then_some(LOG_POINTER),
            relay.then_some(RELAY_LOGIN_POINTER),
            code.then_some(NEW_CODE_POINTER),
            offer.then_some(ANSWER_OFFER_POINTER),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    pub(super) fn style(&self, theme: &Theme) -> Style {
        if self.only_informs() {
            return theme.text.subdued;
        }
        match self.severity() {
            SettingsDiagnosticSeverity::Error => theme.feedback.error,
            SettingsDiagnosticSeverity::Warning | SettingsDiagnosticSeverity::AtNextStart => {
                theme.feedback.warning
            }
        }
    }

    fn glyph(&self) -> &'static str {
        if self.only_informs() {
            return INFORMATION_GLYPH;
        }
        match self.severity() {
            SettingsDiagnosticSeverity::Error => ERROR_GLYPH,
            SettingsDiagnosticSeverity::Warning | SettingsDiagnosticSeverity::AtNextStart => {
                WARNING_GLYPH
            }
        }
    }
}

/// How many keys a startup ignored one at a time, named with their Config
/// Document while they all come from the same one.
fn ignored_keys_clause(diagnostics: &[NoticeDiagnostic<'_>]) -> Option<String> {
    let keyed = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.key.is_some())
        .collect::<Vec<_>>();
    let (first, rest) = keyed.split_first()?;
    let noun = if rest.is_empty() { "key" } else { "keys" };
    let count = keyed.len();
    if rest.iter().all(|diagnostic| diagnostic.file == first.file) {
        return Some(format!("{count} {noun} ignored in {}", file_name(first)));
    }
    Some(format!("{count} {noun} ignored"))
}

/// A diagnostic's message up to the detail it trails: the loader words every
/// one as "ignored because …", with whatever the parser or the filesystem said
/// after a colon. The clause before that colon is the Notice's sentence; the
/// detail is the Log's.
fn headline(message: &str) -> &str {
    message
        .split_once(':')
        .map_or(message, |(headline, _)| headline)
        .trim_end()
}

/// Config Documents are named by their file alone. The Log carries the path
/// the Notice has no room for.
fn file_name(diagnostic: &NoticeDiagnostic<'_>) -> String {
    diagnostic
        .file
        .file_name()
        .unwrap_or(diagnostic.file.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_demotion_names_each_image_and_agrees_with_how_many_there_are() {
        assert_eq!(
            AttachmentDemotion::NoLongerStored.summary(&["Image 2"]),
            "Image 2 is no longer on the server; its label stays as text"
        );
        assert_eq!(
            AttachmentDemotion::NoLongerStored.summary(&["Image 1", "Image 3"]),
            "Image 1 and Image 3 are no longer on the server; their labels stay as text"
        );
        assert_eq!(
            AttachmentDemotion::LeftBehind.summary(&["Image 1"]),
            "Image 1 is on another server; its label stays as text"
        );
        assert_eq!(
            AttachmentDemotion::LeftBehind.summary(&["Image 1", "Image 2", "Image 4"]),
            "Image 1, Image 2, and Image 4 are on another server; their labels stay as text"
        );
    }

    #[test]
    fn a_newer_remote_is_said_once_quietly_and_never_again() {
        let mut notice = ApplicationNotice::default();

        notice.receive_newer_remote("studio");
        let shown = notice.showing().expect("the newer Remote is said").clone();
        assert_eq!(
            shown.text(120),
            "i studio runs a newer Shaman; some things may not show",
            "it points nowhere, there being nothing to do"
        );
        assert!(shown.only_informs(), "it reads quietly");

        notice.receive_newer_remote("studio");
        assert_eq!(
            notice.showing(),
            Some(&shown),
            "another change from the same Remote says nothing more"
        );

        notice.showing().expect("still shown").mark_shown();
        assert!(notice.dismiss());
        notice.receive_newer_remote("studio");
        assert!(
            notice.showing().is_none(),
            "once dismissed it does not return for that Remote"
        );

        notice.receive_newer_remote("attic");
        assert!(
            notice
                .showing()
                .is_some_and(|shown| shown.text(120).starts_with("i attic runs a newer Shaman")),
            "another Remote is said of in its own right"
        );
    }

    #[test]
    fn a_newer_remote_beside_a_warning_reads_as_the_warning_does() {
        let mut notice = ApplicationNotice::default();
        notice.receive_newer_remote("studio");
        notice.receive_relay_login_needed("relay.example.test", Uuid::nil());

        let shown = notice.showing().expect("both are said");

        assert!(!shown.only_informs());
        assert_eq!(
            shown.text(200),
            "! studio runs a newer Shaman; some things may not show; \
             Login needed at relay.example.test · /relay to log in"
        );
    }

    #[test]
    fn each_demotion_raises_its_own_notice_after_the_last_was_dismissed() {
        let mut notice = ApplicationNotice::default();
        notice.receive_demoted_attachments(&[], AttachmentDemotion::NoLongerStored);
        assert!(notice.showing().is_none(), "nothing demoted says nothing");

        notice.receive_demoted_attachments(&["Image 1"], AttachmentDemotion::NoLongerStored);
        notice
            .showing()
            .expect("the demotion is shown")
            .mark_shown();
        assert!(notice.dismiss());
        notice.receive_demoted_attachments(&["Image 1"], AttachmentDemotion::NoLongerStored);
        assert!(
            notice
                .showing()
                .is_some_and(|shown| shown.text(120).contains("Image 1 is no longer")),
            "the same image demoted again is a new condition"
        );
    }
}
