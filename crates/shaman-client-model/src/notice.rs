//! Shared Notices raised by the model about Shaman's own behavior rather than
//! about a Session (see `CONTEXT.md`: **Notice**).
//!
//! Each Notice carries a [`NoticeKind`] (so a newer Notice replaces an older
//! one of its kind), a [`NoticeIdentity`] (so a dismissed condition never
//! returns while a distinct condition may raise a new Notice), a
//! [`NoticeSeverity`], and one plain sentence. A Client presents one Notice at
//! a time — the desktop app in its notice strip across the top of the main
//! view — and may keep Notices of its own beside these.

use shaman_protocol::{
    IdentityBacking, IdentityKindId, IdentityNoticeDismissal, IdentityStanding, Outlook,
    SettingsDiagnostic, SettingsDiagnosticSeverity,
};

use crate::remotes::{RemoteLeftReason, RemoteRenames};

/// What a Client tells its reader where its own Server answers as a new
/// instance this Client did not ask for.
pub const SERVER_RESTARTED: &str = crate::connection::SERVER_RESTARTED;

/// What the desktop app tells its reader while this machine's Server has not
/// yet been onboarded in a terminal.
pub const NOT_ONBOARDED: &str = "Finish setting up Shaman in a terminal: run `shaman`";

/// What the Notice of Serving that could not start, as the Server started,
/// for want of its identity key says, before where to act on it.
pub const IDENTITY_STARTUP_BLOCKED: &str =
    "Serving could not start because hardware identity is unavailable";

/// What the Notice of Serving that could not start, as the Server started,
/// for an identity key software keeps that is lost for good says, before
/// where to act on it.
pub const IDENTITY_STARTUP_KEY_LOST: &str =
    "Serving could not start because this server's identity key is lost";

/// What the Notice of an identity key the hardware refused for good while the
/// Server ran says, before where to act on it.
pub const IDENTITY_RUNTIME_FAILED: &str = "This server's hardware identity key can no longer sign";

/// What the Notice of a software-backed identity key that hardware could keep
/// instead says, before where to act on it.
pub const IDENTITY_SOFTWARE_KEY: &str =
    "This server's identity key is software-backed, and hardware security is available";

/// What the Notice of a stronger voluntary post-quantum identity upgrade says,
/// before where to act on it.
pub const IDENTITY_UPGRADE_AVAILABLE: &str =
    "A stronger identity option is available on this machine";

/// How loudly a Notice reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoticeSeverity {
    /// Informational: nothing went wrong.
    Info,
    /// Something to be aware of or fix when convenient.
    Warning,
    /// A configuration or runtime problem.
    Error,
}

/// The family a Notice belongs to: a newer Notice replaces an older active
/// Notice of the same kind so one condition never stacks copies of itself.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum NoticeKind {
    /// This machine's own Server answered as an unasked new instance.
    ServerRestarted,
    /// Startup or configuration diagnostics on an effective-settings snapshot.
    SettingsDiagnostics,
    /// A Config Document differs on keys that take effect at the next start.
    DocumentDiffers,
    /// A Remote newer than this Client sent a change this Client does not know.
    NewerRemote(String),
    /// Attachment labels in a draft were demoted to plain text.
    AttachmentsDemoted,
    /// The Remote the Outlook was turned toward ended its Pairing or could not
    /// be spoken with, turning the Outlook back to this machine's Landing.
    RemoteEnded,
    /// Serving, asked for as this machine's own Server started, could not
    /// start for want of its identity key.
    IdentityStartupBlocked,
    /// The hardware refused this machine's own Server's identity key for good
    /// while the Server ran.
    IdentityRuntimeFailed,
    /// This machine's own Server's identity key is software-backed where
    /// hardware could keep it instead.
    IdentitySoftwareKeyHardwareAvailable,
    /// An update was applied, failed, and was rolled back.
    UpdateRolledBack,
}

/// What an identity Notice says, and what its reader does about it at
/// `/serve`, apart, for each Client to point there in its own way.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IdentityNoticeWords {
    pub summary: &'static str,
    pub act: &'static str,
}

/// The exact condition a Notice speaks for: once dismissed, that identity
/// stays dismissed for the run while a distinct identity (such as a later
/// Server instance or a different set of changed keys) may raise anew.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NoticeIdentity {
    /// The Server instance id (raw bytes) that restarted unasked.
    ServerRestarted([u8; 16]),
    /// Startup/configuration diagnostics summarised by their rendered sentence.
    StartupDiagnostics(String),
    /// The dotted keys a Config Document differs on.
    DocumentDiffers(Vec<String>),
    /// The Remote name that sent an unknown change.
    NewerRemote(String),
    /// One demotion event, numbered monotonically.
    AttachmentsDemoted(u64),
    /// One return to this machine's Landing from an ended or incompatible
    /// Remote, numbered monotonically.
    RemoteEnded(u64),
    /// Serving could not start for want of hardware to keep the identity
    /// key, or of a hardware-backed key lost for good, for this cause.
    IdentityStartupBlocked(String),
    /// Serving could not start for want of an identity key software keeps,
    /// lost for good, for this cause.
    IdentityStartupKeyLost(String),
    /// The hardware refused the identity key for good, for this cause.
    IdentityRuntimeFailed(String),
    /// The software-backed identity key of this fingerprint could be kept by
    /// hardware instead.
    IdentitySoftwareKeyHardwareAvailable(String),
    /// A stronger post-quantum identity upgrade (`best_available`) is available
    /// for the working identity (`fingerprint`); dismissed persistently per pair.
    IdentityUpgradeAvailable {
        fingerprint: String,
        best_available: IdentityKindId,
    },
    /// One rollback, by its id, whose Notice the Server gave this Client.
    UpdateRolledBack(uuid::Uuid),
}

impl NoticeIdentity {
    /// What a Notice of this condition says and what its reader does about
    /// it at `/serve`, where it is one of the Server's identity key: each
    /// points there, where its reader acts on fallback, replacement or
    /// recovery.
    pub fn identity_words(&self) -> Option<IdentityNoticeWords> {
        let (summary, act) = match self {
            Self::IdentityStartupBlocked(_) => (IDENTITY_STARTUP_BLOCKED, "resolve"),
            Self::IdentityStartupKeyLost(_) => (IDENTITY_STARTUP_KEY_LOST, "resolve"),
            Self::IdentityRuntimeFailed(_) => (IDENTITY_RUNTIME_FAILED, "recover"),
            Self::IdentitySoftwareKeyHardwareAvailable(_) => {
                (IDENTITY_SOFTWARE_KEY, "move to hardware")
            }
            Self::IdentityUpgradeAvailable { .. } => {
                (IDENTITY_UPGRADE_AVAILABLE, "upgrade identity")
            }
            Self::ServerRestarted(_)
            | Self::StartupDiagnostics(_)
            | Self::DocumentDiffers(_)
            | Self::NewerRemote(_)
            | Self::AttachmentsDemoted(_)
            | Self::RemoteEnded(_)
            | Self::UpdateRolledBack(_) => return None,
        };
        Some(IdentityNoticeWords { summary, act })
    }

    /// What this machine's own Server is asked to keep of this condition's
    /// dismissal, where it keeps any: only the Notice of a software-backed
    /// key hardware could keep stays dismissed for that key's fingerprint
    /// across Server restarts, and for every Client of it.
    pub fn persisted_dismissal(&self) -> Option<IdentityNoticeDismissal> {
        match self {
            Self::IdentitySoftwareKeyHardwareAvailable(fingerprint) => {
                Some(IdentityNoticeDismissal {
                    fingerprint: fingerprint.clone(),
                    best_available: None,
                })
            }
            Self::IdentityUpgradeAvailable {
                fingerprint,
                best_available,
            } => Some(IdentityNoticeDismissal {
                fingerprint: fingerprint.clone(),
                best_available: Some(*best_available),
            }),
            _ => None,
        }
    }
}

/// One Notice held by the model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelNotice {
    pub kind: NoticeKind,
    pub identity: NoticeIdentity,
    pub severity: NoticeSeverity,
    pub text: String,
    /// The log the Notice points its reader at, where it points at one.
    pub log: Option<std::path::PathBuf>,
}

/// The Notices the model holds for a Client to show, newest last.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelNotices {
    active: Vec<ModelNotice>,
    dismissed: Vec<NoticeIdentity>,
    demotions: u64,
    remote_endings: u64,
}

impl ModelNotices {
    /// The newest active Notice, which is the one to show when showing one at
    /// a time.
    pub fn showing(&self) -> Option<&ModelNotice> {
        self.active.last()
    }

    /// All active Notices, from oldest to newest.
    pub fn active(&self) -> &[ModelNotice] {
        &self.active
    }

    /// Raises `notice`, unless its exact identity was already dismissed or is
    /// already active; a newer Notice replaces any older active Notice of the
    /// same kind.
    pub fn raise(&mut self, notice: ModelNotice) {
        if self.dismissed.contains(&notice.identity) {
            return;
        }
        if self
            .active
            .iter()
            .any(|existing| existing.identity == notice.identity)
        {
            return;
        }
        self.active.retain(|existing| existing.kind != notice.kind);
        self.active.push(notice);
    }

    /// Removes any active Notice of `kind` without marking it dismissed (used
    /// when a condition resolves on its own, such as clean settings arriving).
    pub fn withdraw_kind(&mut self, kind: &NoticeKind) {
        self.active.retain(|existing| &existing.kind != kind);
    }

    /// Dismisses the active Notice matching `identity` and remembers its
    /// identity so that exact condition does not return.
    pub fn dismiss(&mut self, identity: &NoticeIdentity) -> bool {
        let before = self.active.len();
        self.active
            .retain(|existing| &existing.identity != identity);
        let removed = self.active.len() != before;
        if removed && !self.dismissed.contains(identity) {
            self.dismissed.push(identity.clone());
        }
        removed
    }

    /// Dismisses the currently showing Notice, if any.
    pub fn dismiss_current(&mut self) -> bool {
        let Some(identity) = self.active.last().map(|notice| notice.identity.clone()) else {
            return false;
        };
        self.dismiss(&identity)
    }

    /// Records that an update was rolled back, the Server having given this
    /// Client its Notice, `text` saying so and pointing at its log.
    pub(crate) fn receive_update_rolled_back(
        &mut self,
        notice: &shaman_protocol::update::RollbackNotice,
        text: &str,
    ) {
        self.raise(ModelNotice {
            kind: NoticeKind::UpdateRolledBack,
            identity: NoticeIdentity::UpdateRolledBack(notice.id),
            severity: NoticeSeverity::Error,
            text: format!("{text}."),
            log: Some(notice.log_path.clone()),
        });
    }

    /// Records that this machine's own Server answered as an unasked new
    /// instance.
    pub(crate) fn receive_server_restarted(&mut self, instance_id: [u8; 16]) {
        self.raise(ModelNotice {
            kind: NoticeKind::ServerRestarted,
            identity: NoticeIdentity::ServerRestarted(instance_id),
            severity: NoticeSeverity::Warning,
            text: SERVER_RESTARTED.to_owned(),
            log: None,
        });
    }

    /// Takes the configuration diagnostics from a freshly pushed
    /// effective-settings snapshot.
    pub(crate) fn receive_settings_diagnostics(&mut self, diagnostics: &[SettingsDiagnostic]) {
        let partitioned = crate::settings::partition_at_next_start(diagnostics);

        match summarize_startup_diagnostics(&partitioned.immediate) {
            Some((severity, summary)) => {
                self.raise(ModelNotice {
                    kind: NoticeKind::SettingsDiagnostics,
                    identity: NoticeIdentity::StartupDiagnostics(summary.clone()),
                    severity,
                    text: summary,
                    log: None,
                });
            }
            None => self.withdraw_kind(&NoticeKind::SettingsDiagnostics),
        }

        match summarize_at_next_start(&partitioned.at_next_start) {
            Some((keys, summary)) => {
                self.raise(ModelNotice {
                    kind: NoticeKind::DocumentDiffers,
                    identity: NoticeIdentity::DocumentDiffers(keys),
                    severity: NoticeSeverity::Warning,
                    text: summary,
                    log: None,
                });
            }
            None => self.withdraw_kind(&NoticeKind::DocumentDiffers),
        }
    }

    /// Records that `remote` sent a change of a kind this Client does not know.
    pub(crate) fn receive_newer_remote(&mut self, remote: &str) {
        self.raise(ModelNotice {
            kind: NoticeKind::NewerRemote(remote.to_owned()),
            identity: NoticeIdentity::NewerRemote(remote.to_owned()),
            severity: NoticeSeverity::Info,
            text: format!(
                "{} runs a newer Shaman; some things may not show.",
                shaman_text::shown_text::shown(remote, 40)
            ),
            log: None,
        });
    }

    /// Records that Attachment labels were left behind on another Server when
    /// turning the Outlook and demoted to plain text.
    pub(crate) fn receive_left_behind_attachments(&mut self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        self.demotions += 1;
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        self.raise(ModelNotice {
            kind: NoticeKind::AttachmentsDemoted,
            identity: NoticeIdentity::AttachmentsDemoted(self.demotions),
            severity: NoticeSeverity::Warning,
            text: format!("{}.", demoted_left_behind_summary(&refs)),
            log: None,
        });
    }

    /// Records that the Remote the Outlook was turned toward left for this
    /// machine's Landing because its Pairing ended or one side must update.
    pub(crate) fn receive_remote_ended(&mut self, remote: &str, reason: RemoteLeftReason) {
        self.remote_endings += 1;
        self.raise(ModelNotice {
            kind: NoticeKind::RemoteEnded,
            identity: NoticeIdentity::RemoteEnded(self.remote_endings),
            severity: NoticeSeverity::Warning,
            text: reason.notice_text(remote),
            log: None,
        });
    }

    /// Takes how this machine's own Server's identity key stands, raising each
    /// identity Notice its standing calls for and withdrawing each it no
    /// longer does. A debug build, or one Cargo runs, keeps its key in a file
    /// and is warned of nothing.
    pub(crate) fn receive_identity_standing(&mut self, standing: &IdentityStanding) {
        let release = standing.release_build;
        let blocked = standing
            .startup_serving_blocked
            .as_ref()
            .filter(|_| release)
            .map(|problem| {
                let cause = problem.cause.clone();
                (
                    // A key software keeps is told as blocking Serving only
                    // where it is lost for good.
                    if problem.hardware_backend.is_some() {
                        NoticeIdentity::IdentityStartupBlocked(cause)
                    } else {
                        NoticeIdentity::IdentityStartupKeyLost(cause)
                    },
                    NoticeSeverity::Warning,
                )
            });
        self.stand(NoticeKind::IdentityStartupBlocked, blocked);
        let failed = standing
            .runtime_permanent_failure
            .as_ref()
            .filter(|_| release)
            .map(|problem| {
                (
                    NoticeIdentity::IdentityRuntimeFailed(problem.cause.clone()),
                    NoticeSeverity::Error,
                )
            });
        self.stand(NoticeKind::IdentityRuntimeFailed, failed);
        let upgrade = if let Some(offer) = &standing.upgrade_offer {
            (release && !offer.dismissed).then(|| {
                (
                    NoticeIdentity::IdentityUpgradeAvailable {
                        fingerprint: offer.current_fingerprint.clone(),
                        best_available: offer.best_available,
                    },
                    NoticeSeverity::Info,
                )
            })
        } else {
            match &standing.backing {
                IdentityBacking::Software {
                    fingerprint,
                    hardware_available: true,
                    notice_dismissed: false,
                    ..
                } if release => Some((
                    NoticeIdentity::IdentitySoftwareKeyHardwareAvailable(fingerprint.clone()),
                    NoticeSeverity::Warning,
                )),
                _ => None,
            }
        };
        self.stand(NoticeKind::IdentitySoftwareKeyHardwareAvailable, upgrade);
    }

    /// Raises the identity Notice of `kind` as `raised` names it, or
    /// withdraws any of that kind where nothing is. The desktop app shows
    /// it as said here, pointing at `/serve` in `shaman`.
    fn stand(&mut self, kind: NoticeKind, raised: Option<(NoticeIdentity, NoticeSeverity)>) {
        let Some((identity, severity, words)) = raised.and_then(|(identity, severity)| {
            let words = identity.identity_words()?;
            Some((identity, severity, words))
        }) else {
            self.withdraw_kind(&kind);
            return;
        };
        self.raise(ModelNotice {
            text: format!(
                "{} — run `shaman` and open /serve to {}.",
                words.summary, words.act
            ),
            kind,
            identity,
            severity,
            log: None,
        });
    }

    /// Re-keys any active or dismissed `NewerRemote` Notices when Remotes are
    /// renamed.
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        for notice in &mut self.active {
            if let NoticeKind::NewerRemote(name) = &mut notice.kind
                && let Some(new_name) = renames.renamed_name(name)
            {
                *name = new_name.to_owned();
                notice.identity = NoticeIdentity::NewerRemote(new_name.to_owned());
                notice.text = format!(
                    "{} runs a newer Shaman; some things may not show.",
                    shaman_text::shown_text::shown(new_name, 40)
                );
            }
        }
        for identity in &mut self.dismissed {
            if let NoticeIdentity::NewerRemote(name) = identity
                && let Some(new_name) = renames.renamed_name(name)
            {
                *name = new_name.to_owned();
            }
        }
    }

    /// Drops any active `NewerRemote` Notice for a removed Remote.
    pub(crate) fn forget_origin(&mut self, origin: &Outlook) {
        let Some(removed) = origin.remote_name() else {
            return;
        };
        self.active.retain(
            |notice| !matches!(&notice.kind, NoticeKind::NewerRemote(name) if name == removed),
        );
    }
}

fn summarize_startup_diagnostics(
    diagnostics: &[&SettingsDiagnostic],
) -> Option<(NoticeSeverity, String)> {
    let mut documents: Vec<&SettingsDiagnostic> = diagnostics
        .iter()
        .copied()
        .filter(|diagnostic| diagnostic.key.is_none())
        .collect();
    documents.sort_by_key(|diagnostic| {
        u8::from(diagnostic.severity == SettingsDiagnosticSeverity::Warning)
    });
    let mut clauses: Vec<String> = documents
        .into_iter()
        .map(|diagnostic| {
            format!(
                "{} {}",
                file_name(diagnostic),
                headline(&diagnostic.message)
            )
        })
        .collect();
    if let Some(ignored) = ignored_keys_clause(diagnostics) {
        clauses.push(ignored);
    }
    if clauses.is_empty() {
        return None;
    }
    let severity = if diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == SettingsDiagnosticSeverity::Error)
    {
        NoticeSeverity::Error
    } else {
        NoticeSeverity::Warning
    };
    let mut summary = clauses.join("; ");
    if !summary.ends_with('.') {
        summary.push('.');
    }
    Some((severity, summary))
}

fn summarize_at_next_start(diagnostics: &[&SettingsDiagnostic]) -> Option<(Vec<String>, String)> {
    let first = diagnostics.first()?;
    let keys: Vec<String> = diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.key.clone())
        .collect();
    if keys.is_empty() {
        return None;
    }
    let summary = format!(
        "{} differs on {}; takes effect at the next start.",
        file_name(first),
        keys.join(", ")
    );
    Some((keys, summary))
}

fn ignored_keys_clause(diagnostics: &[&SettingsDiagnostic]) -> Option<String> {
    let keyed: Vec<&SettingsDiagnostic> = diagnostics
        .iter()
        .copied()
        .filter(|diagnostic| diagnostic.key.is_some())
        .collect();
    let (first, rest) = keyed.split_first()?;
    let noun = if rest.is_empty() { "key" } else { "keys" };
    let count = keyed.len();
    if rest.iter().all(|diagnostic| diagnostic.file == first.file) {
        return Some(format!("{count} {noun} ignored in {}", file_name(first)));
    }
    Some(format!("{count} {noun} ignored"))
}

fn headline(message: &str) -> &str {
    message
        .split_once(':')
        .map_or(message, |(headline, _)| headline)
        .trim_end()
}

fn file_name(diagnostic: &SettingsDiagnostic) -> String {
    diagnostic
        .file
        .file_name()
        .unwrap_or(diagnostic.file.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn demoted_left_behind_summary(names: &[&str]) -> String {
    let one = names.len() == 1;
    let joined = match names {
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
        [] => String::new(),
    };
    let what = if one {
        "is on another server"
    } else {
        "are on another server"
    };
    let labels = if one {
        "its label stays"
    } else {
        "their labels stay"
    };
    format!("{joined} {what}; {labels} as text")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn diagnostic(
        severity: SettingsDiagnosticSeverity,
        file: &str,
        key: Option<&str>,
        message: &str,
    ) -> SettingsDiagnostic {
        SettingsDiagnostic {
            severity,
            file: PathBuf::from(file),
            key: key.map(str::to_owned),
            message: message.to_owned(),
        }
    }

    #[test]
    fn newer_notice_of_the_same_kind_replaces_older_and_dismissed_identity_stays_gone() {
        let mut notices = ModelNotices::default();
        let first = [1u8; 16];
        let second = [2u8; 16];

        notices.receive_server_restarted(first);
        assert_eq!(notices.active().len(), 1);
        assert_eq!(notices.showing().unwrap().text, SERVER_RESTARTED);

        notices.receive_server_restarted(second);
        assert_eq!(
            notices.active().len(),
            1,
            "newer server restart replaces the older one"
        );
        assert_eq!(
            notices.showing().unwrap().identity,
            NoticeIdentity::ServerRestarted(second)
        );

        assert!(notices.dismiss_current());
        assert!(notices.showing().is_none());

        // The dismissed instance does not return, while a third instance does.
        notices.receive_server_restarted(second);
        assert!(notices.showing().is_none());
        let third = [3u8; 16];
        notices.receive_server_restarted(third);
        assert_eq!(
            notices.showing().unwrap().identity,
            NoticeIdentity::ServerRestarted(third)
        );
    }

    #[test]
    fn settings_diagnostics_summarize_and_clear_when_clean() {
        let mut notices = ModelNotices::default();
        notices.receive_settings_diagnostics(&[
            diagnostic(
                SettingsDiagnosticSeverity::Error,
                "/etc/shaman/config.toml",
                None,
                "ignored because it could not be parsed: line 3",
            ),
            diagnostic(
                SettingsDiagnosticSeverity::Warning,
                "/etc/shaman/config.toml",
                Some("appearance.mode"),
                "ignored because unknown value: neon",
            ),
        ]);
        let shown = notices.showing().expect("a diagnostics notice");
        assert_eq!(shown.severity, NoticeSeverity::Error);
        assert_eq!(
            shown.text,
            "config.toml ignored because it could not be parsed; 1 key ignored in config.toml."
        );

        notices.receive_settings_diagnostics(&[]);
        assert!(
            notices.showing().is_none(),
            "clean settings withdraw stale diagnostics"
        );
    }

    #[test]
    fn at_next_start_diagnostics_name_the_differing_keys() {
        let mut notices = ModelNotices::default();
        notices.receive_settings_diagnostics(&[
            diagnostic(
                SettingsDiagnosticSeverity::AtNextStart,
                "/home/u/.config/shaman/config.toml",
                Some("providers.claude.enabled"),
                "changed on disk",
            ),
            diagnostic(
                SettingsDiagnosticSeverity::AtNextStart,
                "/home/u/.config/shaman/config.toml",
                Some("providers.codex.enabled"),
                "changed on disk",
            ),
        ]);
        let shown = notices.showing().expect("at-next-start notice");
        assert_eq!(shown.kind, NoticeKind::DocumentDiffers);
        assert_eq!(
            shown.text,
            "config.toml differs on providers.claude.enabled, providers.codex.enabled; takes effect at the next start."
        );
    }

    #[test]
    fn newer_remote_and_left_behind_attachments_format_plainly() {
        let mut notices = ModelNotices::default();
        notices.receive_newer_remote("studio");
        assert_eq!(
            notices.showing().unwrap().text,
            "studio runs a newer Shaman; some things may not show."
        );
        assert_eq!(notices.showing().unwrap().severity, NoticeSeverity::Info);

        notices.receive_left_behind_attachments(&["Image 1".to_owned(), "Image 2".to_owned()]);
        assert_eq!(
            notices.showing().unwrap().text,
            "Image 1 and Image 2 are on another server; their labels stay as text."
        );
        // Dismissing the newest reveals the older undismissed notice beneath it.
        assert!(notices.dismiss_current());
        assert_eq!(
            notices.showing().unwrap().kind,
            NoticeKind::NewerRemote("studio".to_owned())
        );
    }

    #[test]
    fn remote_ended_notices_replace_prior_kind_and_reraise_after_dismissal() {
        let mut notices = ModelNotices::default();
        notices.receive_remote_ended("studio", RemoteLeftReason::RemoteOlder);
        assert_eq!(
            notices.showing().unwrap().text,
            "studio runs an older Shaman. Update it there to reach it."
        );
        assert_eq!(notices.showing().unwrap().kind, NoticeKind::RemoteEnded);

        // A newer RemoteEnded replaces an active older one rather than stacking.
        notices.receive_remote_ended("studio", RemoteLeftReason::RemovedByRemote);
        assert_eq!(notices.active().len(), 1);
        assert_eq!(
            notices.showing().unwrap().text,
            "studio removed this machine. Pair with it again from `shaman` in a terminal."
        );

        // Dismissing clears it, and a later return still shows with a fresh identity.
        assert!(notices.dismiss_current());
        assert!(notices.showing().is_none());
        notices.receive_remote_ended("studio", RemoteLeftReason::LocalOlder);
        assert_eq!(
            notices.showing().unwrap().text,
            "Update Shaman on this machine to reach studio."
        );
    }
}
