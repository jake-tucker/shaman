//! Process-wide OS Notification posting, formatting, and identity (E15, seam 4).
//!
//! The shared model (`shaman-client-model`) decides when a top-level Session raises, replaces, or withdraws a
//! Notification and hands each change out typed (`NotificationChange`). This module turns those calls into fixed-word
//! OS notifications through one [`NotificationPoster`] for the process, keyed by top-level [`SessionReference`],
//! behind [`crate::os::OsNotifications`], whose recording stand-in lets tests verify every rule, word, replacement,
//! withdrawal, and click without touching an OS notification daemon.
//!
//! Nothing from a Transcript ever enters a Notification: the title is the Session's Title, the body is the fixed
//! sentence for its kind followed by a second line naming the Workspace (preceded by its Remote with `›`), and every
//! Notification is silent with no buttons.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use shaman_client_model::checkouts_and_paths::CheckoutsAndPaths;
use shaman_client_model::notifications::{NotificationCall, NotificationChange};
use shaman_protocol::{Outlook, SessionReference};

use crate::launch;
use crate::os::{NotificationIdentity, OsNotification, OsNotifications};
use crate::platform::Platform;
use crate::sessions;
use shaman_managed_client::channel::Channel;

/// The 256 px PNG placed beside `shaman-desktop.exe` on Windows for toast icons (`IconUri`).
pub(crate) const WINDOWS_TOAST_ICON: &str = "app-icon-256.png";

/// The separator between a Remote's name and its Workspace's name on a Notification's second line, matching Sidebar
/// rows and the band.
const REMOTE_SEPARATOR: &str = "›";

/// Builds the OS notification identity for `platform` on `channel`, given the app's own `executable` path where known.
///
/// - **Windows**: writes `HKCU\Software\Classes\AppUserModelId\<id>` per Channel with the Channel's display name and
///   `app-icon-256.png` beside the executable as `IconUri`, so a copy unpacked by hand notifies like an installed one.
/// - **Linux**: names the app and its `<id>.desktop` entry for `org.freedesktop.Notifications`.
/// - **macOS**: the OS reads name, bundle id, and icon from the `.app` bundle, so `icon` is `None`.
pub(crate) fn identity(
    platform: Platform,
    channel: &Channel,
    executable: Option<&Path>,
) -> NotificationIdentity {
    let icon = (platform == Platform::Windows)
        .then(|| {
            executable
                .and_then(Path::parent)
                .map(|dir| dunce::simplified(&dir.join(WINDOWS_TOAST_ICON)).to_path_buf())
        })
        .flatten();
    NotificationIdentity {
        id: launch::app_id(channel),
        name: sessions::window_title(channel),
        icon,
    }
}

/// Stable OS notification identifier for a top-level Session. Posting again under the same id replaces the standing
/// notification in place on macOS, Windows, and Linux.
pub(crate) fn notification_id(session: &SessionReference) -> String {
    match &session.origin {
        Outlook::Local => format!("local:{}", session.session_id.as_uuid()),
        Outlook::Remote(remote) => format!("remote:{remote}:{}", session.session_id.as_uuid()),
    }
}

/// The second line of a Notification's body: the Workspace's name, preceded by its Remote's name where the Session
/// lives on a Remote.
pub(crate) fn format_place(known: &CheckoutsAndPaths, call: &NotificationCall) -> String {
    let workspace = known.workspace_name(&call.session.origin, &call.workspace.path);
    match call.session.origin.remote_name() {
        Some(remote) if !workspace.is_empty() => format!("{remote} {REMOTE_SEPARATOR} {workspace}"),
        Some(remote) => remote.to_owned(),
        None => workspace,
    }
}

/// Turns a typed [`NotificationCall`] and its formatted place line into the silent, buttonless OS notification payload.
pub(crate) fn format_notification(call: &NotificationCall, place: &str) -> OsNotification {
    let body = if place.is_empty() {
        call.body().to_owned()
    } else {
        format!("{}\n{place}", call.body())
    };
    OsNotification {
        id: notification_id(&call.session),
        title: call.title.clone(),
        body,
    }
}

struct StandingPost {
    call: NotificationCall,
    os: OsNotification,
    /// The payload last handed to the OS backend, or `None` while deferred ahead of the first frame.
    posted: Option<OsNotification>,
}

struct PosterState {
    ready: bool,
    standing: HashMap<SessionReference, StandingPost>,
    by_id: HashMap<String, SessionReference>,
}

enum OsOp {
    Post(OsNotification),
    Remove(String),
}

/// The one Notification poster for the process, keyed by top-level [`SessionReference`] (seam 4).
///
/// Multiple windows or models over the same Server may call into the same poster for the same Session; the poster
/// keeps one standing entry per top-level Session and avoids duplicate posts when the payload is unchanged.
pub(crate) struct NotificationPoster {
    backend: Box<dyn OsNotifications>,
    state: Mutex<PosterState>,
}

impl NotificationPoster {
    /// Creates a process poster over `backend`. When `defer_until_ready` is true (Linux, where the first D-Bus call
    /// may wait up to 2.5 s), OS calls are held until [`Self::mark_ready`] runs after the first frame.
    pub(crate) fn new(backend: Box<dyn OsNotifications>, defer_until_ready: bool) -> Arc<Self> {
        Arc::new(Self {
            backend,
            state: Mutex::new(PosterState {
                ready: !defer_until_ready,
                standing: HashMap::new(),
                by_id: HashMap::new(),
            }),
        })
    }

    /// Registers the app's identity with the OS backend before any window opens.
    pub(crate) fn register(&self, identity: &NotificationIdentity) -> Result<(), String> {
        self.backend.register(identity)
    }

    /// Each read gets its own answer so a late reply can't overwrite a newer check after a focus change.
    pub(crate) fn permission(&self, wake: rune::Waker) -> Arc<OnceLock<rune_notify::Permission>> {
        let answer = Arc::new(OnceLock::new());
        let reply = answer.clone();
        self.backend.permission(Box::new(move |permission| {
            let _ = reply.set(permission);
            wake();
        }));
        answer
    }

    /// Marks the window's first frame ready and flushes any standing Notifications that arrived before it.
    pub(crate) fn mark_ready(&self) {
        let to_post = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.ready {
                return;
            }
            state.ready = true;
            let mut pending: Vec<OsNotification> = Vec::new();
            for entry in state.standing.values_mut() {
                if entry.posted.as_ref() != Some(&entry.os) {
                    entry.posted = Some(entry.os.clone());
                    pending.push(entry.os.clone());
                }
            }
            pending.sort_by(|left, right| left.id.cmp(&right.id));
            pending
        };
        for notification in to_post {
            self.backend.post(&notification);
        }
    }

    /// Applies `changes` emitted by a [`shaman_client_model::client::ClientModel`], formatting each raise's second
    /// line with `place_of`.
    pub(crate) fn apply_changes(
        &self,
        changes: &[NotificationChange],
        place_of: impl Fn(&NotificationCall) -> String,
    ) {
        if changes.is_empty() {
            return;
        }
        let ops = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let ready = state.ready;
            let mut ops = Vec::with_capacity(changes.len());
            for change in changes {
                match change {
                    NotificationChange::Raise(call) => {
                        let place = place_of(call);
                        let os = format_notification(call, &place);
                        if let Some(existing) = state.standing.get_mut(&call.session) {
                            existing.call = (**call).clone();
                            existing.os = os.clone();
                            if ready && existing.posted.as_ref() != Some(&os) {
                                existing.posted = Some(os.clone());
                                ops.push(OsOp::Post(os));
                            }
                        } else {
                            let posted = ready.then(|| os.clone());
                            if ready {
                                ops.push(OsOp::Post(os.clone()));
                            }
                            state.by_id.insert(os.id.clone(), call.session.clone());
                            state.standing.insert(
                                call.session.clone(),
                                StandingPost {
                                    call: (**call).clone(),
                                    os,
                                    posted,
                                },
                            );
                        }
                    }
                    NotificationChange::Withdraw(session) => {
                        if let Some(removed) = state.standing.remove(session) {
                            state.by_id.remove(&removed.os.id);
                            if removed.posted.is_some() {
                                ops.push(OsOp::Remove(removed.os.id));
                            }
                        }
                    }
                }
            }
            ops
        };
        for op in ops {
            match op {
                OsOp::Post(notification) => self.backend.post(&notification),
                OsOp::Remove(id) => self.backend.remove(&[id.as_str()]),
            }
        }
    }

    /// The Notification call currently standing for OS notification `id`, or `None` if it was already withdrawn (a
    /// press that races a withdrawal opens nothing).
    pub(crate) fn standing_by_id(&self, id: &str) -> Option<NotificationCall> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let session = state.by_id.get(id)?;
        state.standing.get(session).map(|entry| entry.call.clone())
    }

    /// The Notification call currently standing for top-level `session`, if any.
    pub(crate) fn standing_by_session(
        &self,
        session: &SessionReference,
    ) -> Option<NotificationCall> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.standing.get(session).map(|entry| entry.call.clone())
    }

    /// Withdraws every standing Notification from the OS, returning how many posted notifications were removed.
    pub(crate) fn withdraw_all(&self) -> usize {
        let ids = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.by_id.clear();
            let mut ids: Vec<String> = state
                .standing
                .drain()
                .filter_map(|(_, entry)| entry.posted.map(|posted| posted.id))
                .collect();
            ids.sort();
            ids
        };
        let count = ids.len();
        if count > 0 {
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            self.backend.remove(&refs);
        }
        count
    }

    /// Returns a guard that withdraws every standing Notification when dropped (fallback for early returns or
    /// non-fast-exit paths).
    pub(crate) fn withdraw_on_drop(self: &Arc<Self>) -> WithdrawOnDrop {
        WithdrawOnDrop(Arc::clone(self))
    }
}

/// Drops all standing Notifications when the guard goes out of scope.
pub(crate) struct WithdrawOnDrop(Arc<NotificationPoster>);

impl Drop for WithdrawOnDrop {
    fn drop(&mut self) {
        let _ = withdraw_for_quit(&self.0);
    }
}

/// Process-wide slot holding the one [`NotificationPoster`] torn down by Rune's [`rune::fast_exit`] hook (seam 3:
/// process-scoped Notification state, never window state).
struct FastExitSlot(OnceLock<Arc<NotificationPoster>>);

impl FastExitSlot {
    const fn new() -> Self {
        Self(OnceLock::new())
    }

    fn install(&self, poster: Arc<NotificationPoster>) {
        let _ = self.0.set(poster);
    }

    fn withdraw(&self) -> usize {
        self.0
            .get()
            .map_or(0, |poster| withdraw_for_quit(poster.as_ref()))
    }
}

static PROCESS_POSTER: FastExitSlot = FastExitSlot::new();

/// Installs `poster` as the process-wide Notification poster withdrawn by [`withdraw_for_fast_exit`] before Rune's
/// fast exit terminates the process (`_exit` / `TerminateProcess`).
pub(crate) fn install_fast_exit_poster(poster: Arc<NotificationPoster>) {
    PROCESS_POSTER.install(poster);
}

/// Withdraws every standing Notification from `poster` as the app quits, giving Linux's background D-Bus worker thread
/// a brief moment to transmit `CloseNotification` when anything was removed.
pub(crate) fn withdraw_for_quit(poster: &NotificationPoster) -> usize {
    let withdrawn = poster.withdraw_all();
    #[cfg(target_os = "linux")]
    if withdrawn > 0 {
        // `rune-notify`'s Linux backend sends `CloseNotification` over D-Bus on its worker thread; give it a brief
        // moment to flush before `_exit` terminates the thread.
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    withdrawn
}

/// Callback handed to [`rune::fast_exit`] in `main`: withdraws every standing Notification right before Rune's fast
/// exit terminates the process.
pub(crate) fn withdraw_for_fast_exit() {
    let _ = PROCESS_POSTER.withdraw();
}

#[cfg(test)]
mod tests;
