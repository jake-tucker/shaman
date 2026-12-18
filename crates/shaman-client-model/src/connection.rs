//! How the Servers a Client reads stand: its own Server's lifecycle, which
//! the managed Client tells it of, and each Origin's recovery after it stops
//! answering, held until the reader is owed the sight of it.

use std::collections::{BTreeSet, HashMap, HashSet};

use shaman_protocol::{
    InterruptionPhase, Outlook, ServerIdentity, ShutdownReason, UnreachableReason,
};

use crate::another_release::AnotherRelease;
use crate::events::{ManagedEvent, RecoveryFailure, RecoveryStatus};

#[cfg(test)]
mod tests;

/// What a Client tells its reader where its own Server answers as a new
/// instance this Client did not ask for: whatever was at work there was
/// stopped, and the Transcript's own rows say what was cut short.
pub const SERVER_RESTARTED: &str = "Shaman's server restarted. Work in progress was stopped.";

/// One Origin's Server recovering: the schedule its stream last reported, and
/// whether that loss has outlived its grace period and so is the reader's to
/// see. A loss inside the grace is held but never drawn, which is what keeps a
/// momentary drop from flickering across the frame.
#[derive(Clone, Debug)]
struct OriginRecovery {
    status: RecoveryStatus,
    /// Interruption presentation phase across the 1 s (`Reconnecting`) and 3 s
    /// (`Unreachable`) ADR-0123 / ADR-0124 thresholds.
    phase: InterruptionPhase,
    presented: bool,
    /// Whether this loss has already reached its final Unreachable grace. One
    /// loss is served once, however many attempts its recovery goes on to make.
    served: bool,
    /// Whether the 1 s `"Reconnecting"` threshold has already been served for
    /// this loss.
    reconnecting_served: bool,
    /// Why the latest attempt failed outright, once an attempt has failed
    /// while this loss goes on retrying.
    last_error: Option<RecoveryFailure>,
    /// Whether the reader explicitly asked to try reaching this Origin again
    /// ("Try again" / `⌘R` / `Ctrl+R`) and that attempt has not yet answered or
    /// failed.
    retrying: bool,
}

/// How the Client's own Server and every Origin it reads stand, as their
/// streams last said.
#[derive(Clone, Debug, Default)]
pub struct Connection {
    /// The Server this Client is connected to, or last was: forgotten as it
    /// connects afresh, and kept past a Manual stop as what it last knew.
    identity: Option<ServerIdentity>,
    /// The instance the next Server to answer is judged against: whichever
    /// last answered, kept as this Client connects afresh, as a desktop
    /// app's every start after a stop does, so one that is another instance
    /// replaced it however this Client came to it.
    replacement_baseline: Option<ServerIdentity>,
    /// What each Origin's connection is presently recovering from, keyed by
    /// the Origin whose Server stopped answering. `Outlook::Local` is this
    /// machine's own Server, whose loss stands the whole frame down (ADR
    /// 0002). A Remote key is the narrower thing the glossary calls
    /// Unreachable — see [`Self::is_unreachable`] — which blocks only what
    /// goes to that Remote and leaves the rest of the Client as live as it
    /// ever was.
    recovering: HashMap<Outlook, OriginRecovery>,
    /// Origins whose connection is working while a single visible session
    /// stream stalled and is refreshing from a fresh snapshot (ADR-0123,
    /// ADR-0124: `"Refreshing session"`).
    session_refreshing: HashSet<Outlook>,
    /// Manual stop preserves the last confirmed identity as useful final
    /// context.
    manually_stopped: bool,
    fatal_error: Option<String>,
    another_release: Option<AnotherRelease>,
    /// Whether this Client asked for a new instance of its own Server, as a
    /// start after a Manual stop or a Restart asks, which the next to answer
    /// is: its answering stopped nothing the reader did not ask to stop.
    new_instance_asked: bool,
}

/// What one event of the Client's own Server's lifecycle came to, where a
/// Client has more to do than read the model again: the Server answering,
/// and above all answering as another instance than the one last heard,
/// which stopped whatever was at work there. A shutdown and a fatal error are
/// told by the event itself, which the Client answers by leaving and by
/// failing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lifecycle {
    /// Nothing beyond what the model's readings now say.
    Unmoved,
    /// The Server answered as the instance this Client last heard, or as the
    /// first it heard, which replaces none.
    Connected,
    /// The Server answered as another instance than the one this Client last
    /// heard. Where this Client did not ask for it (`asked` false), it tells
    /// its reader so in a Notice, in the words of [`SERVER_RESTARTED`]; one
    /// it asked for, as a start after a Manual stop or a Restart is, raises
    /// none.
    Replaced { asked: bool },
}

impl Connection {
    /// The identity of the Server this Client is connected to, or last was
    /// before a Manual stop; none as it connects afresh.
    pub fn identity(&self) -> Option<&ServerIdentity> {
        self.identity.as_ref()
    }

    /// Whether the Client's own Server was stopped by its reader, and has
    /// not been connected to since.
    pub fn manually_stopped(&self) -> bool {
        self.manually_stopped
    }

    /// Why the managed Client can reach no Server, until it connects again.
    pub fn fatal_error(&self) -> Option<&str> {
        self.fatal_error.as_deref()
    }

    /// Which side to update where the Server the managed Client recovered to
    /// is of another release, until it connects again.
    pub fn another_release(&self) -> Option<AnotherRelease> {
        self.another_release
    }

    /// This Client asked for a new instance of its own Server, which the next
    /// to answer is.
    pub(crate) fn note_new_instance_asked(&mut self) {
        self.new_instance_asked = true;
    }

    /// The new instance this Client asked for will not answer: what asked
    /// for it ended before any Server did.
    pub(crate) fn forget_new_instance_asked(&mut self) {
        self.new_instance_asked = false;
    }

    /// Whether this Client has asked for a new instance of its own Server
    /// that has not answered yet.
    pub fn new_instance_asked(&self) -> bool {
        self.new_instance_asked
    }

    /// Takes one event of the Client's own Server's lifecycle, heard from
    /// `origin`, and says what it came to. Only this machine's own Server has
    /// a lifecycle this Client follows, so anything of it heard from a
    /// Remote — a connection, a loss, a recovery, a shutdown or a fatal error
    /// — is not this to take, and moves nothing: a Remote's loss is its own
    /// reachability, taken by [`Self::take_origin_reachability`], and never
    /// the whole frame's.
    pub(crate) fn take_lifecycle(&mut self, origin: &Outlook, event: &ManagedEvent) -> Lifecycle {
        if *origin != Outlook::Local {
            return Lifecycle::Unmoved;
        }
        match event {
            ManagedEvent::Connecting => {
                self.identity = None;
                self.end_recovery(&Outlook::Local);
                self.manually_stopped = false;
                self.fatal_error = None;
                self.another_release = None;
                Lifecycle::Unmoved
            }
            ManagedEvent::Connected(health) => {
                // The ask is answered by the first to answer after it,
                // whichever instance that is.
                let asked = std::mem::take(&mut self.new_instance_asked);
                let replaced = self
                    .replacement_baseline
                    .as_ref()
                    .is_some_and(|heard| heard.instance_id != health.instance_id);
                self.identity = Some(health.identity.clone());
                self.replacement_baseline = Some(health.identity.clone());
                self.end_recovery(&Outlook::Local);
                self.manually_stopped = false;
                self.fatal_error = None;
                self.another_release = None;
                if replaced {
                    Lifecycle::Replaced { asked }
                } else {
                    Lifecycle::Connected
                }
            }
            ManagedEvent::Recovering(status) => {
                self.begin_recovery(Outlook::Local, status.clone());
                self.manually_stopped = false;
                self.fatal_error = None;
                self.another_release = None;
                Lifecycle::Unmoved
            }
            ManagedEvent::RecoveryAttemptFailed(failure) => {
                if let Some(held) = self.recovering.get_mut(&Outlook::Local) {
                    held.last_error = Some(*failure);
                }
                Lifecycle::Unmoved
            }
            ManagedEvent::RemoteRecovered => {
                self.end_recovery(&Outlook::Local);
                Lifecycle::Unmoved
            }
            ManagedEvent::ServerShutdown(shutdown) => {
                if shutdown.reason == ShutdownReason::Manual {
                    self.end_recovery(&Outlook::Local);
                    self.manually_stopped = true;
                    self.fatal_error = None;
                    self.another_release = None;
                }
                Lifecycle::Unmoved
            }
            ManagedEvent::Fatal(error) => {
                self.withhold_recovery(&Outlook::Local);
                self.fatal_error = Some(error.clone());
                Lifecycle::Unmoved
            }
            ManagedEvent::AnotherRelease(release) => {
                self.withhold_recovery(&Outlook::Local);
                self.another_release = Some(*release);
                Lifecycle::Unmoved
            }
            _ => Lifecycle::Unmoved,
        }
    }

    /// Takes what an Origin-stamped catalog event says of that Origin's
    /// reachability, whether or not the Outlook is turned toward it: a Remote
    /// that stops answering blocks what goes to that Remote and nothing else,
    /// and one that answers again, or whose whole catalog is read afresh, is
    /// recovered.
    pub(crate) fn take_origin_reachability(&mut self, origin: &Outlook, event: &ManagedEvent) {
        match event {
            ManagedEvent::Recovering(status) => self.begin_recovery(origin.clone(), status.clone()),
            // A Remote refusing this side what it may not do there answers.
            ManagedEvent::RemoteRecovered
            | ManagedEvent::SessionCatalogReconciled(_)
            | ManagedEvent::RemoteForbidden(_) => {
                self.end_recovery(origin);
            }
            _ => {}
        }
    }

    /// Notes that one Origin's Server has stopped answering. A loss already
    /// being drawn goes on being drawn across the attempts that follow, so the
    /// grace period is served once per loss rather than once per retry. Any
    /// in-flight manual retry attempt has now reported back as failed, so
    /// `"Trying…"` returns to `"Try again"`.
    pub(crate) fn begin_recovery(&mut self, origin: Outlook, status: RecoveryStatus) {
        let definitive = status
            .unreachable
            .as_ref()
            .is_some_and(|reason| !matches!(reason, UnreachableReason::Unknown));
        let (phase, presented, served, reconnecting_served, last_error) =
            self.recovering.get(&origin).map_or(
                if definitive {
                    (InterruptionPhase::Unreachable, true, true, true, None)
                } else {
                    (InterruptionPhase::SilentStale, false, false, false, None)
                },
                |held| {
                    if definitive {
                        (
                            InterruptionPhase::Unreachable,
                            true,
                            true,
                            true,
                            held.last_error,
                        )
                    } else {
                        (
                            held.phase,
                            held.presented,
                            held.served,
                            held.reconnecting_served,
                            held.last_error,
                        )
                    }
                },
            );
        self.session_refreshing.remove(&origin);
        self.recovering.insert(
            origin,
            OriginRecovery {
                status,
                phase,
                presented,
                served,
                reconnecting_served,
                last_error,
                retrying: false,
            },
        );
    }

    /// Notes that the reader explicitly asked to retry reaching `origin` now
    /// ("Try again" / `⌘R` / `Ctrl+R`). Ends any remaining grace period so the
    /// status stays visible as `"Trying…"` until the attempt answers or fails.
    pub fn begin_retry(&mut self, origin: &Outlook) {
        if let Some(held) = self.recovering.get_mut(origin) {
            held.phase = InterruptionPhase::Unreachable;
            held.served = true;
            held.reconnecting_served = true;
            held.presented = true;
            held.retrying = true;
        }
    }

    /// Whether an explicit retry attempt for `origin` is currently in flight
    /// (showing `"Trying…"` and disabled until it answers or fails).
    pub fn is_retrying(&self, origin: &Outlook) -> bool {
        self.recovering
            .get(origin)
            .is_some_and(|held| held.retrying)
    }

    /// Immediately presents `origin`'s recovery if it is currently waiting out
    /// its grace period — as when a reader attempts a refused act inside the
    /// 1-second grace.
    pub fn present_recovery_now(&mut self, origin: &Outlook) {
        self.present_recovery(origin);
    }

    /// An Origin answers again, or is past recovering. Reconnection is
    /// silent: what was drawn about the loss simply leaves.
    pub(crate) fn end_recovery(&mut self, origin: &Outlook) {
        self.recovering.remove(origin);
        self.session_refreshing.remove(origin);
    }

    /// Marks or clears session-only refresh (`"Refreshing session"`) on a
    /// working connection when a single session stream stalled (ADR-0124).
    pub fn set_session_refreshing(&mut self, origin: Outlook, refreshing: bool) {
        if refreshing {
            self.session_refreshing.insert(origin);
        } else {
            self.session_refreshing.remove(&origin);
        }
    }

    /// Whether `origin` is currently refreshing a stalled session stream on an
    /// otherwise working connection.
    pub fn is_session_refreshing(&self, origin: &Outlook) -> bool {
        !self.recovering.contains_key(origin) && self.session_refreshing.contains(origin)
    }

    /// Returns the ADR-0123 / ADR-0124 [`InterruptionPhase`] for `origin`.
    pub fn interruption_phase(&self, origin: &Outlook) -> InterruptionPhase {
        if let Some(held) = self.recovering.get(origin) {
            held.phase
        } else if self.session_refreshing.contains(origin) {
            InterruptionPhase::RefreshingSession
        } else {
            InterruptionPhase::Connected
        }
    }

    /// Carries any recovery state held for renamed Remotes over in one atomic
    /// pass.
    pub(crate) fn rename_origins(&mut self, renames: &crate::remotes::RemoteRenames) {
        renames.rekey_origin_map(&mut self.recovering);
        let refreshed: HashSet<Outlook> = self
            .session_refreshing
            .drain()
            .map(|origin| match origin {
                Outlook::Remote(name) => {
                    Outlook::Remote(renames.renamed_name(&name).map_or(name, str::to_owned))
                }
                Outlook::Local => Outlook::Local,
            })
            .collect();
        self.session_refreshing = refreshed;
    }

    /// Advances a recovering Remote past the 1-second threshold to subdued
    /// `"Reconnecting"` (ADR-0123, ADR-0124). Local losses and definitive
    /// failures escalate straight to [`Self::present_recovery`].
    pub(crate) fn present_reconnecting(&mut self, origin: &Outlook) {
        if *origin == Outlook::Local {
            self.present_recovery(origin);
            return;
        }
        if let Some(held) = self.recovering.get_mut(origin)
            && !held.reconnecting_served
        {
            held.reconnecting_served = true;
            if held
                .status
                .unreachable
                .as_ref()
                .is_some_and(|r| !matches!(r, UnreachableReason::Unknown))
            {
                held.phase = InterruptionPhase::Unreachable;
                held.served = true;
                held.presented = true;
            } else if !held.served {
                held.phase = InterruptionPhase::Reconnecting;
            }
        }
    }

    /// One Origin's loss has outlived its grace (3 s for Remotes, 1 s for
    /// Local, or immediately on a refused act / definitive failure) and
    /// becomes `"Unreachable"`.
    pub(crate) fn present_recovery(&mut self, origin: &Outlook) {
        if let Some(held) = self.recovering.get_mut(origin)
            && !held.served
        {
            held.phase = InterruptionPhase::Unreachable;
            held.reconnecting_served = true;
            held.served = true;
            held.presented = true;
        }
    }

    /// Holds a loss back from the frame again while the recovery itself
    /// stands, which is what a Fatal error does: the modal comes down, the
    /// reading behind it does not.
    pub(crate) fn withhold_recovery(&mut self, origin: &Outlook) {
        if let Some(held) = self.recovering.get_mut(origin) {
            held.presented = false;
        }
    }

    /// Every Remote Origin whose loss is still inside the 1-second silent
    /// handoff window before showing subdued `"Reconnecting"`.
    pub fn origins_awaiting_reconnecting(&self) -> BTreeSet<Outlook> {
        self.recovering
            .iter()
            .filter(|(origin, held)| {
                origin.remote_name().is_some() && !held.reconnecting_served && !held.served
            })
            .map(|(origin, _)| origin.clone())
            .collect()
    }

    /// Every Origin whose loss is still waiting out its final Unreachable
    /// grace period (1 s for Local, 3 s for Remotes).
    pub fn origins_awaiting_grace(&self) -> BTreeSet<Outlook> {
        self.recovering
            .iter()
            .filter(|(_, held)| !held.served)
            .map(|(origin, _)| origin.clone())
            .collect()
    }

    /// Every Origin recovering, drawn yet or not, with how its recovery
    /// stands.
    pub fn recoveries(&self) -> impl Iterator<Item = (&Outlook, &RecoveryStatus)> {
        self.recovering
            .iter()
            .map(|(origin, held)| (origin, &held.status))
    }

    /// How an Origin's recovery stands, whether or not its loss is drawn yet.
    #[cfg(test)]
    pub(crate) fn recovery(&self, origin: &Outlook) -> Option<&RecoveryStatus> {
        self.recovering.get(origin).map(|held| &held.status)
    }

    /// The loss an Origin is presenting: one that has outlived its grace and
    /// so is the reader's to see.
    pub fn presented_recovery(&self, origin: &Outlook) -> Option<&RecoveryStatus> {
        self.recovering
            .get(origin)
            .filter(|held| held.presented)
            .map(|held| &held.status)
    }

    /// Whether this machine's own Server's loss is the reader's to see, which
    /// stands the whole frame down. A Remote that stops answering is scoped
    /// to itself.
    pub fn local_loss_presented(&self) -> bool {
        self.presented_recovery(&Outlook::Local).is_some()
    }

    /// Why the latest recovery attempt for this machine's own Server failed
    /// outright once its loss is presented, or `None` while the first attempt
    /// is still under way or no loss is presented.
    pub fn local_recovery_error(&self) -> Option<RecoveryFailure> {
        self.recovering
            .get(&Outlook::Local)
            .filter(|held| held.presented)
            .and_then(|held| held.last_error)
    }

    /// Whether this Origin is the thing the glossary calls Unreachable or
    /// currently refreshing a stalled session stream, so stale actions
    /// (Send, Stop, Approval, Questionnaire) are disabled immediately.
    pub fn is_unreachable(&self, origin: &Outlook) -> bool {
        origin.remote_name().is_some()
            && (self.recovering.contains_key(origin) || self.session_refreshing.contains(origin))
    }

    /// Why an Origin cannot be reached, where its reader can do something
    /// about it, as its latest attempt said: known whether or not its loss is
    /// drawn yet, and gone once it answers again.
    pub fn unreachable_reason(&self, origin: &Outlook) -> Option<&UnreachableReason> {
        self.recovering.get(origin)?.status.unreachable.as_ref()
    }

    /// The Relay address requiring a login to reach `origin`, if its latest
    /// unreachable reason is [`UnreachableReason::RelayLoginNeeded`].
    pub fn relay_login_needed(&self, origin: &Outlook) -> Option<&str> {
        self.unreachable_reason(origin)?.relay_login_needed()
    }

    /// Whether any paired Remote is currently Unreachable.
    pub fn has_unreachable_remote(&self) -> bool {
        self.recovering
            .keys()
            .any(|origin| origin.remote_name().is_some())
    }

    /// The refusal sentence when `origin` is an Unreachable Remote, or `None`
    /// when it is answering or Local. Every refusal for a lost Remote — a key,
    /// a slash, a palette row, a menu item, or a Sidebar row — draws from this
    /// one sentence.
    pub fn unreachable_refusal(&self, origin: &Outlook) -> Option<String> {
        if !self.is_unreachable(origin) {
            return None;
        }
        let remote = origin.remote_name()?;
        let why = self
            .unreachable_reason(origin)
            .map(|reason| format!(" · {}", unreachable_reason_brief(reason)))
            .unwrap_or_default();
        Some(format!(
            "{remote} is unreachable{why}; this waits until it answers"
        ))
    }

    /// The refusal words when a picture is dropped or pasted toward an
    /// Unreachable Remote, or `None` when `origin` is answering or Local.
    pub fn unreachable_picture_refusal(&self, origin: &Outlook) -> Option<String> {
        if !self.is_unreachable(origin) {
            return None;
        }
        let remote = origin.remote_name()?;
        Some(format!(
            "{remote} is unreachable; pictures can't be attached until it answers"
        ))
    }
}

/// `reason` in brief, for a one-line refusal or status banner that names the
/// Remote first.
pub fn unreachable_reason_brief(reason: &UnreachableReason) -> String {
    match reason {
        UnreachableReason::RelayCapReached { limit, .. } => {
            let connections = if *limit == 1 {
                "connection"
            } else {
                "connections"
            };
            format!("Relay cap reached: {limit} joined {connections}")
        }
        UnreachableReason::RelayDifferentAccounts { relay, .. } => {
            format!("Accounts differ at {relay}")
        }
        UnreachableReason::RelayLoginNeeded { relay } => format!("login needed at {relay}"),
        UnreachableReason::WslDistroMissing { distro } => {
            format!("WSL distro {distro} is missing")
        }
        UnreachableReason::WslServerStopped { distro } => {
            format!("Shaman in {distro} is stopped")
        }
        UnreachableReason::WslDistroStopped { distro } => {
            format!("WSL distro {distro} is stopped")
        }
        UnreachableReason::WslUnavailable { detail } => format!("WSL unavailable: {detail}"),
        UnreachableReason::Unknown => "Unreachable".to_owned(),
    }
}

/// `reason` in full, with what its reader can do about it, for the three
/// actionable Relay reasons (`RelayCapReached`, `RelayDifferentAccounts`,
/// `RelayLoginNeeded`), or `None` for an unknown reason. Shared by the TUI and
/// the desktop app so both speak the exact same sentences.
pub fn unreachable_reason_actionable_in_full(reason: &UnreachableReason) -> Option<String> {
    match reason {
        UnreachableReason::RelayCapReached { relay, limit } => {
            let connections = if *limit == 1 {
                "connection"
            } else {
                "connections"
            };
            Some(format!(
                "Your account has reached the relay's cap of {limit} {connections} joined at \
                 once at {relay}, so it joins no more until one ends; ask the relay's operator \
                 to raise the cap if that is too few"
            ))
        }
        UnreachableReason::RelayDifferentAccounts { relay, account } => Some(format!(
            "Accounts differ at the relay at {relay}: this server is logged in there as {} ({}) \
             and the remote under another account, and a relay joins only servers logged in \
             under the same one, so log this server in there as the user the remote is logged \
             in as, or pair the two directly",
            account.username, account.provider
        )),
        UnreachableReason::RelayLoginNeeded { relay } => Some(format!(
            "Login needed at the relay at {relay}: it joins this server to nothing until this \
             server logs in there, so log in to try again"
        )),
        UnreachableReason::WslDistroMissing { distro } => Some(format!(
            "WSL distro {distro} is no longer registered on this machine; remove this remote, or \
             set it up again if you recreated the distro"
        )),
        UnreachableReason::WslServerStopped { distro } => Some(format!(
            "Shaman inside WSL distro {distro} was stopped manually; try again to start it"
        )),
        UnreachableReason::WslDistroStopped { distro } => Some(format!(
            "WSL distro {distro} is stopped; try again to wake it"
        )),
        UnreachableReason::WslUnavailable { detail } => {
            Some(format!("WSL is unavailable on this machine: {detail}"))
        }
        UnreachableReason::Unknown => None,
    }
}

/// `reason` in full, with what its user can do about it, including a fallback
/// sentence for an unknown reason.
pub fn unreachable_reason_in_full(reason: &UnreachableReason) -> String {
    unreachable_reason_actionable_in_full(reason).unwrap_or_else(|| {
        "This Remote can't be reached, for a reason this Shaman does not know.".to_owned()
    })
}

/// The CLI command a user runs in a terminal to log into `relay`, copied by
/// `"Copy login command"`.
pub fn relay_login_command(relay: &str) -> String {
    format!("shaman relay login {relay}")
}

#[cfg(test)]
mod phase2_threshold_tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::Duration;

    fn transient_status() -> RecoveryStatus {
        RecoveryStatus {
            attempt: 1,
            retry_in: Duration::from_secs(2),
            unreachable: None,
        }
    }

    #[test]
    fn interruption_thresholds_disable_stale_actions_at_zero_then_reconnecting_then_unreachable() {
        let mut conn = Connection::default();
        let studio = Outlook::Remote("studio".to_owned());

        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::Connected
        );
        assert!(!conn.is_unreachable(&studio));

        // At t = 0: quiet UI (SilentStale), but stale actions are disabled immediately!
        conn.begin_recovery(studio.clone(), transient_status());
        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::SilentStale
        );
        assert!(conn.is_unreachable(&studio));
        assert!(conn.presented_recovery(&studio).is_none());
        assert_eq!(
            conn.origins_awaiting_reconnecting(),
            BTreeSet::from([studio.clone()])
        );
        assert_eq!(
            conn.origins_awaiting_grace(),
            BTreeSet::from([studio.clone()])
        );

        // At t = 1 s: subdued Reconnecting (still not Unreachable).
        conn.present_reconnecting(&studio);
        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::Reconnecting
        );
        assert!(conn.is_unreachable(&studio));
        assert!(conn.presented_recovery(&studio).is_none());
        assert!(conn.origins_awaiting_reconnecting().is_empty());
        assert_eq!(
            conn.origins_awaiting_grace(),
            BTreeSet::from([studio.clone()])
        );

        // At t = 3 s: Unreachable with full banner and retry offer.
        conn.present_recovery(&studio);
        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::Unreachable
        );
        assert!(conn.presented_recovery(&studio).is_some());
        assert!(conn.origins_awaiting_grace().is_empty());

        // Recovery clears quietly.
        conn.end_recovery(&studio);
        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::Connected
        );
        assert!(!conn.is_unreachable(&studio));
        assert!(conn.presented_recovery(&studio).is_none());
    }

    #[test]
    fn definitive_reason_escalates_immediately_and_session_refresh_stays_scoped() {
        let mut conn = Connection::default();
        let studio = Outlook::Remote("studio".to_owned());

        // Session-only refresh on a working connection disables stale actions
        // without reporting the remote unreachable.
        conn.set_session_refreshing(studio.clone(), true);
        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::RefreshingSession
        );
        assert!(conn.is_unreachable(&studio));
        assert!(conn.presented_recovery(&studio).is_none());
        conn.set_session_refreshing(studio.clone(), false);
        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::Connected
        );

        // Definitive UnreachableReason escalates immediately to Unreachable at t = 0.
        conn.begin_recovery(
            studio.clone(),
            RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_secs(2),
                unreachable: Some(UnreachableReason::RelayLoginNeeded {
                    relay: "https://relay.example.com".to_owned(),
                }),
            },
        );
        assert_eq!(
            conn.interruption_phase(&studio),
            InterruptionPhase::Unreachable
        );
        assert!(conn.presented_recovery(&studio).is_some());
        assert!(conn.origins_awaiting_reconnecting().is_empty());
        assert!(conn.origins_awaiting_grace().is_empty());
    }
}
