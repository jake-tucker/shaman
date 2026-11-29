//! The "Restart server" confirmation dialog and its transition into the
//! "Restarting Shaman…" overlay (spec E13; `CONTEXT.md`: **Restart**).
//!
//! Reached from the shell-environment notice strip's "Restart server" action
//! and from `SemanticCommandId::ServerRestart` among the listed commands.
//! Counts the Sessions on this machine's own Server with a working Turn that
//! will be interrupted, states that it restarts this machine's own Server
//! whatever the Outlook is turned to, keeps its button busy while the shell's
//! environment is read, and hands off to the reconnect overlay reading
//! "Restarting Shaman…" with no grace once the replacement begins.

use rune::{El, Key, KeyEvent, Mods, Tx, col, el, rich, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};
use shaman_client_model::chord::Key as ModelKey;
use shaman_managed_client::RestartStage;
use shaman_protocol::Outlook;

use crate::chords::{bare_chord, button_label_with_key, format_chord, tooltip_with_chord};
use crate::start::{StartFailure, StartRequest};
use crate::whole_window::{self, ServerStanding};
use crate::window::Window;

/// Title and primary button label for the Restart confirmation dialog.
pub(crate) const TITLE: &str = "Restart server";

/// Primary button label while reading the shell's environment before stopping
/// the old Server.
pub(crate) const READING: &str = "Reading environment…";

/// Secondary button label.
pub(crate) const CANCEL: &str = "Cancel";

/// Maximum width of the Restart confirmation dialog, in points.
const DIALOG_WIDTH: f32 = 460.0;

/// What the window holds for a Restart in progress: the confirmation dialog,
/// whether the "Restarting Shaman…" overlay stands immediately with no grace,
/// and any post-stop failure reported while that overlay stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RestartState {
    pub(crate) dialog: Option<RestartDialog>,
    pub(crate) restarting: bool,
    pub(crate) overlay_error: Option<StartFailure>,
}

impl RestartState {
    /// Clears all Restart UI state (for example, when the run ends).
    pub(crate) fn clear(&mut self) {
        self.dialog = None;
        self.restarting = false;
        self.overlay_error = None;
    }

    /// Clears the "Restarting Shaman…" overlay once a Server answers.
    pub(crate) fn clear_overlay(&mut self) {
        self.restarting = false;
        self.overlay_error = None;
    }
}

/// State of the "Restart server" confirmation dialog while it stands open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RestartDialog {
    /// True once the reader confirmed Restart and the start thread has been
    /// asked to replace the Server.
    pub(crate) busy: bool,
    /// True once [`RestartStage::ReadingEnvironment`] has landed (Unix
    /// non-terminal shell read), switching the busy button's label to
    /// [`READING`].
    pub(crate) reading_environment: bool,
    /// Failure from a Restart attempt that ended before the old Server stopped.
    pub(crate) error: Option<StartFailure>,
}

/// Plain sentence stating that Restart replaces this machine's own server
/// whatever the Outlook is turned to.
pub(crate) fn scope_sentence(outlook: &Outlook) -> String {
    match outlook {
        Outlook::Local => {
            "This restarts Shaman's server on this machine. Every session is kept.".to_owned()
        }
        Outlook::Remote(remote) => format!(
            "This restarts Shaman's server on this machine. Sessions on {remote} aren't affected."
        ),
    }
}

/// Plain sentence counting the Sessions on this machine's Server with a working
/// Turn that will be interrupted.
pub(crate) fn working_sentence(count: usize) -> String {
    match count {
        0 => "No sessions are working right now.".to_owned(),
        1 => "1 session has a working turn and will be interrupted.".to_owned(),
        n => format!("{n} sessions have a working turn and will be interrupted."),
    }
}

fn bare(mods: Mods) -> bool {
    !(mods.shift || mods.alt || mods.ctrl || mods.cmd || mods.logo)
}

/// Keys while the Restart confirmation dialog stands open: Return restarts and
/// Esc cancels; while busy, both are swallowed so nothing leaks beneath the
/// modal.
fn dialog_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let busy = window
        .restart
        .dialog
        .as_ref()
        .is_some_and(|dialog| dialog.busy);
    if ev.key == Key::Escape {
        if !busy {
            window.cancel_restart_dialog();
        }
        return true;
    }
    if ev.key == Key::Enter && bare(ev.mods) {
        if !busy {
            window.confirm_restart_server();
        }
        return true;
    }
    false
}

impl Window {
    /// Whether the "Restart server" confirmation dialog is open over the panes.
    pub(crate) fn restart_dialog_open(&self) -> bool {
        self.restart.dialog.is_some()
    }

    /// Opens the "Restart server" confirmation dialog while attached and not
    /// already behind the reconnect overlay.
    pub(crate) fn open_restart_dialog(&mut self) {
        if !matches!(self.server, ServerStanding::Attached) || self.reconnect_overlay_open() {
            return;
        }
        if self.restart.dialog.is_some() {
            return;
        }
        self.leave_aside();
        self.queue.focused = false;
        self.sidebar.search.focused = false;
        self.composer.focused = false;
        self.restart.dialog = Some(RestartDialog {
            busy: false,
            reading_environment: false,
            error: None,
        });
    }

    /// Confirms the Restart: marks the dialog's button busy and asks the start
    /// thread to replace the Server. Keeps the button label `"Restart server"`
    /// until [`RestartStage::ReadingEnvironment`] actually arrives so Windows
    /// and terminal-launched Unix never flash `"Reading environment…"`.
    pub(crate) fn confirm_restart_server(&mut self) {
        let Some(dialog) = self.restart.dialog.as_mut() else {
            return;
        };
        if dialog.busy {
            return;
        }
        dialog.busy = true;
        dialog.reading_environment = false;
        dialog.error = None;
        self.start.ask(StartRequest::Restart);
    }

    /// Cancels the Restart confirmation dialog when not busy and returns focus
    /// cleanly to the composer when no other overlay stands underneath.
    pub(crate) fn cancel_restart_dialog(&mut self) {
        if self
            .restart
            .dialog
            .as_ref()
            .is_some_and(|dialog| dialog.busy)
        {
            return;
        }
        self.restart.dialog = None;
        self.synced_surface = None;
        if self.model.diff_sheet().is_none()
            && self.model.open_approval().is_none()
            && !self.has_picker_open()
            && !self.model.is_subagent_session()
            && !self.model.subagent_picker().is_open()
        {
            self.composer.focused = true;
        }
    }

    /// Lands one [`RestartStage`] from the start thread.
    pub(crate) fn land_restart_stage(&mut self, stage: RestartStage) {
        if !matches!(self.server, ServerStanding::Attached) {
            return;
        }
        match stage {
            RestartStage::ReadingEnvironment => {
                self.restart.dialog = Some(RestartDialog {
                    busy: true,
                    reading_environment: true,
                    error: None,
                });
            }
            RestartStage::Stopping => {
                self.restart.dialog = None;
                self.restart.restarting = true;
                self.restart.overlay_error = None;
                self.note_new_instance_asked();
            }
            RestartStage::Launching => {
                // Overlay is already standing from Stopping; keep it standing
                // until the successor answers.
                self.restart.dialog = None;
                self.restart.restarting = true;
            }
        }
    }

    /// Lands a failed Restart attempt from the start thread. `stopped_old_server`
    /// tells authoritatively whether the old Server had already released the
    /// Channel (so post-stop launch failures stay on the "Restarting Shaman…"
    /// overlay even if they arrive before `ManagedEvent::Recovering`, while
    /// pre-stop failures return to the confirmation dialog).
    pub(crate) fn land_restart_failed(&mut self, failure: StartFailure, stopped_old_server: bool) {
        if !matches!(self.server, ServerStanding::Attached) {
            return;
        }
        if stopped_old_server {
            self.restart.dialog = None;
            self.restart.restarting = true;
            self.restart.overlay_error = Some(failure);
        } else {
            self.restart.restarting = false;
            self.restart.overlay_error = None;
            self.model.forget_new_instance_asked();
            self.restart.dialog = Some(RestartDialog {
                busy: false,
                reading_environment: false,
                error: Some(failure),
            });
        }
    }
}

/// Pushes the "Restart server" confirmation dialog and its scrim into `layer`
/// when open.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(dialog) = &window.restart.dialog else {
        return;
    };
    let c = &kit.c;
    let working = window.model.local_working_sessions();
    let busy = dialog.busy;

    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));

    let close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close")
        .disabled(busy)
        .build(kit)
        .key("restart-server-close")
        .size(22.0, 22.0);
    let close_button = if busy {
        close_button
    } else {
        close_button
            .help(tooltip_with_chord("Close", &esc_hint))
            .shortcut_hint(esc_hint.clone())
            .on_press(Window::cancel_restart_dialog)
    };

    let header = row()
        .key("restart-server-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(TITLE)
                .key("restart-server-title")
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(close_button);

    let mut body = col()
        .key("restart-server-body")
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(10.0)
        .child(
            text(scope_sentence(window.model.outlook()))
                .key("restart-server-scope")
                .font(kit.ty.body)
                .color(c.text_base)
                .wrap(),
        )
        .child(
            text(working_sentence(working))
                .key("restart-server-working")
                .font(kit.ty.body)
                .color(if working > 0 {
                    c.warning.fg
                } else {
                    c.text_muted
                })
                .wrap(),
        );

    if let Some(failure) = &dialog.error {
        let sentence = whole_window::cause(&failure.cause, window.development);
        let (said, spans) = whole_window::prose(&sentence);
        body = body.child(
            rich(said, spans)
                .key("restart-server-error")
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }

    let confirm = if busy {
        let label = if dialog.reading_environment {
            READING
        } else {
            TITLE
        };
        let spinner = Spinner::new().size(12.0).color(c.text_base).build(kit);
        Button::new(label)
            .variant(ButtonVariant::Loading)
            .control_size(ControlSize::Regular)
            .label_with(move |font, ink| {
                row()
                    .gap(6.0)
                    .center_y()
                    .child(spinner)
                    .child(text(label).font(font).color(ink))
            })
            .build(kit)
            .key("restart-server-confirm")
            .busy(true)
    } else {
        let variant = if working > 0 {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Contrast
        };
        Button::new(TITLE)
            .variant(variant)
            .control_size(ControlSize::Regular)
            .label_with(button_label_with_key(TITLE, enter_hint))
            .on_press(Window::confirm_restart_server)
            .build(kit)
            .key("restart-server-confirm")
            .default_button()
            .autofocus()
    };

    let footer = row()
        .key("restart-server-footer")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(el().grow(1.0))
        .child(
            Button::new(CANCEL)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .disabled(busy)
                .label_with(button_label_with_key(CANCEL, esc_hint))
                .on_press(Window::cancel_restart_dialog)
                .build(kit)
                .key("restart-server-cancel"),
        )
        .child(confirm);

    let panel = col()
        .key("restart-server-dialog")
        .role("dialog")
        .label(TITLE)
        .w_full()
        .max_w(DIALOG_WIDTH)
        .min_w(0.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .token_motion(kit.motion.overlay)
        .child(header)
        .child(body)
        .child(footer);

    let panel = kit.elevate(panel, &kit.elevation.overlay);
    let panel = if busy {
        panel.modal_trap()
    } else {
        panel
            .modal(true, Window::cancel_restart_dialog)
            .modal_click_outside(true)
    };
    let panel = panel.on_key_preview(dialog_key);

    layer.push(
        el().key("restart-server-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .token_motion(kit.motion.overlay)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("restart-server-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(panel),
    );
}

#[cfg(test)]
mod tests {
    use rune::{Key, KeyEvent, Mods, Runtime};
    use shaman_client_model::commands::SemanticCommandId;
    use shaman_managed_client::{RestartStage, StartupFailure};
    use shaman_protocol::{
        AppearanceMode, Outlook, RemoteStatus, SessionStanding, SessionTimestamp,
    };

    use super::*;
    use crate::fixtures;
    use crate::reconnect::RESTARTING;
    use crate::shell_env::{ShellEnvCause, ShellEnvGrade, ShellEnvOutcome};
    use crate::start::{Cause, StartEvent, StartFailure, StartRequest};
    use crate::testing::{
        NOW, Opened, Opening, answered_as, element, find, land, pose, press, running, running_as,
        settings, text_of,
    };
    use crate::window::Window;

    fn key(rt: &mut Runtime<Window>, key: Key) {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    }

    fn focused(rt: &Runtime<Window>) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key)
    }

    fn is_disabled(rt: &Runtime<Window>, key: &str) -> bool {
        rt.accessibility_tree()
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(key))
            .is_some_and(|(_, node)| node.is_disabled())
    }

    fn is_busy(rt: &Runtime<Window>, key: &str) -> bool {
        rt.accessibility_tree()
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(key))
            .is_some_and(|(_, node)| node.is_busy())
    }

    #[test]
    fn shell_environment_notice_carries_restart_server_action_and_opens_the_dialog() {
        for (grade, cause) in [
            (ShellEnvGrade::LoginFallback, ShellEnvCause::TimedOut),
            (
                ShellEnvGrade::Failed,
                ShellEnvCause::ShellNotSupported(Some("nushell".to_owned())),
            ),
        ] {
            let Opened { mut rt, .. } = Opening::new().open();
            let _replies = running(&mut rt);
            land(
                &mut rt,
                StartEvent::ShellEnvironment(ShellEnvOutcome::FellShort { grade, cause }),
            );

            let action = element(&rt, "notice-strip-action");
            assert_eq!(action.role, "button");
            assert_eq!(action.label.as_deref(), Some(TITLE));

            press(&mut rt, "notice-strip-action");
            let dialog = element(&rt, "restart-server-dialog");
            assert_eq!(dialog.role, "dialog");
            assert_eq!(dialog.label.as_deref(), Some(TITLE));
            assert_eq!(text_of(&rt, "restart-server-title"), TITLE);
        }
    }

    #[test]
    fn server_restart_command_opens_the_dialog_and_esc_cancels_returning_focus_to_composer() {
        let Opened {
            mut rt,
            mut requests,
            ..
        } = Opening::new().open();
        let _replies = running(&mut rt);

        press(&mut rt, "composer");
        assert!(rt.state.composer.focused);

        rt.update(|window, tx| {
            assert!(window.run_command(SemanticCommandId::ServerRestart, tx));
        });
        rt.frame(0.0);
        assert!(find(&rt, "restart-server-dialog").is_some());
        assert!(!rt.state.composer.focused);
        assert_eq!(
            focused(&rt).as_deref(),
            Some("restart-server-confirm"),
            "confirm button holds focus on open"
        );

        // Esc cancels without asking for a Restart and restores focus to the composer.
        key(&mut rt, Key::Escape);
        assert!(find(&rt, "restart-server-dialog").is_none());
        assert_eq!(requests.try_next(), None);
        assert!(rt.state.composer.focused);
    }

    #[test]
    fn dialog_counts_local_working_sessions_and_names_this_machine_even_on_a_remote_outlook() {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);

        // 0 working sessions on Local.
        rt.update(|window, _| window.open_restart_dialog());
        rt.frame(0.0);
        assert_eq!(
            text_of(&rt, "restart-server-scope"),
            "This restarts Shaman's server on this machine. Every session is kept."
        );
        assert_eq!(
            text_of(&rt, "restart-server-working"),
            "No sessions are working right now."
        );
        rt.update(|window, _| window.cancel_restart_dialog());
        rt.frame(0.0);

        // 1 working session on Local.
        let s1 = fixtures::session();
        let s2 = fixtures::session();
        let now = SessionTimestamp(NOW);
        rt.update({
            let s1 = s1.clone();
            let s2 = s2.clone();
            move |window, _| {
                fixtures::listing(
                    window,
                    vec![
                        fixtures::standing(
                            fixtures::listed(&s1, "Working one"),
                            SessionStanding::Working,
                            now,
                        ),
                        fixtures::listed(&s2, "Idle two"),
                    ],
                );
                window.open_restart_dialog();
            }
        });
        rt.frame(0.0);
        assert_eq!(
            text_of(&rt, "restart-server-working"),
            "1 session has a working turn and will be interrupted."
        );

        // Turn Outlook to a Remote with working Remote sessions: dialog still counts Local's 1 and
        // says it restarts this machine's own server.
        let r1 = fixtures::session();
        rt.update({
            let r1 = r1.clone();
            move |window, _| {
                window.cancel_restart_dialog();
                fixtures::remotes(
                    window,
                    vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
                );
                window.turn_outlook(Outlook::Remote("studio".to_owned()));
                let remote_reqs = window.model.sidebar_mut().take_listing_requests();
                if let Some(req) = remote_reqs.first() {
                    window.model.sidebar_mut().load(
                        req,
                        vec![fixtures::standing(
                            fixtures::listed(&r1, "Remote work"),
                            SessionStanding::Working,
                            now,
                        )],
                    );
                }
                window.open_restart_dialog();
            }
        });
        rt.frame(0.0);
        assert_eq!(
            text_of(&rt, "restart-server-scope"),
            "This restarts Shaman's server on this machine. Sessions on studio aren't affected."
        );
        assert_eq!(
            text_of(&rt, "restart-server-working"),
            "1 session has a working turn and will be interrupted."
        );

        // Multiple working sessions on Local.
        rt.update({
            let s1 = s1.clone();
            let s2 = s2.clone();
            move |window, _| {
                window.turn_outlook(Outlook::Local);
                fixtures::listing(
                    window,
                    vec![
                        fixtures::standing(
                            fixtures::listed(&s1, "Working one"),
                            SessionStanding::Working,
                            now,
                        ),
                        fixtures::standing(
                            fixtures::listed(&s2, "Working two"),
                            SessionStanding::Working,
                            now,
                        ),
                    ],
                );
                window.open_restart_dialog();
            }
        });
        rt.frame(0.0);
        assert_eq!(
            text_of(&rt, "restart-server-working"),
            "2 sessions have a working turn and will be interrupted."
        );
    }

    #[test]
    fn return_restarts_button_stays_busy_during_shell_read_then_overlay_stands_with_no_grace_and_no_restart_notice()
     {
        let Opened {
            mut rt,
            mut requests,
            ..
        } = Opening::new().open();
        let first_instance = uuid::Uuid::new_v4();
        let _replies = running_as(&mut rt, first_instance);

        // Open a Session and leave a draft in the composer.
        let session = fixtures::session();
        let mut snapshot = fixtures::snapshot(&session, "Stay open across restart");
        fixtures::conversation(&mut snapshot, 1);
        rt.update({
            let snapshot = snapshot.clone();
            move |window, _| fixtures::open(window, snapshot)
        });
        rt.frame(0.0);
        press(&mut rt, "composer");
        rt.key(KeyEvent {
            key: Key::Text("kept draft".to_owned()),
            mods: Mods::default(),
        });
        rt.frame(0.0);

        // Open dialog and press Return: sends StartRequest::Restart and marks button busy without
        // prematurely flashing "Reading environment…" before ReadingEnvironment lands.
        rt.update(|window, _| window.open_restart_dialog());
        rt.frame(0.0);
        key(&mut rt, Key::Enter);
        assert_eq!(requests.try_next(), Some(StartRequest::Restart));
        assert!(is_disabled(&rt, "restart-server-confirm"));
        assert!(is_busy(&rt, "restart-server-confirm"));
        assert_eq!(
            element(&rt, "restart-server-confirm").label.as_deref(),
            Some(TITLE),
            "button keeps 'Restart server' label until ReadingEnvironment actually lands"
        );

        land(
            &mut rt,
            StartEvent::RestartStage(RestartStage::ReadingEnvironment),
        );
        let confirm = element(&rt, "restart-server-confirm");
        assert!(
            is_disabled(&rt, "restart-server-confirm"),
            "button is non-interactive while busy"
        );
        assert!(
            is_busy(&rt, "restart-server-confirm"),
            "button announces busy state to assistive technology"
        );
        assert_eq!(confirm.label.as_deref(), Some(READING));
        assert!(is_disabled(&rt, "restart-server-cancel"));

        // Esc and Return do nothing while busy reading the shell.
        key(&mut rt, Key::Escape);
        key(&mut rt, Key::Enter);
        assert!(find(&rt, "restart-server-dialog").is_some());
        assert_eq!(requests.try_next(), None);

        // Transition to Stopping: dialog closes, reconnect overlay stands IMMEDIATELY with NO
        // grace, reading "Restarting Shaman…", panes beneath it inert.
        land(&mut rt, StartEvent::RestartStage(RestartStage::Stopping));
        assert!(find(&rt, "restart-server-dialog").is_none());
        assert!(find(&rt, "reconnect-scrim").is_some());
        let overlay = element(&rt, "reconnect-overlay");
        assert_eq!(overlay.role, "alertdialog");
        assert_eq!(overlay.label.as_deref(), Some("Restarting Shaman"));
        assert_eq!(text_of(&rt, "reconnect-title"), RESTARTING);
        assert!(element(&rt, "composer").inert);
        assert!(rt.state.model.connection().new_instance_asked());

        land(&mut rt, StartEvent::RestartStage(RestartStage::Launching));
        assert!(find(&rt, "reconnect-overlay").is_some());
        assert_eq!(text_of(&rt, "reconnect-title"), RESTARTING);

        // New Server answers: overlay clears, draft stays, and NO "server restarted" notice stands.
        let second_instance = uuid::Uuid::new_v4();
        land(&mut rt, answered_as(second_instance));
        land(&mut rt, settings(AppearanceMode::System));
        assert!(find(&rt, "reconnect-overlay").is_none());
        assert!(!element(&rt, "composer").inert);
        assert_eq!(rt.state.composer.text, "kept draft");
        assert!(
            find(&rt, "notice-strip-text").is_none(),
            "this window raises no 'server restarted' notice for its own Restart"
        );
    }

    #[test]
    fn a_restart_that_fails_before_stopping_shows_the_error_in_the_dialog() {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);

        rt.update(|window, _| window.open_restart_dialog());
        rt.frame(0.0);
        press(&mut rt, "restart-server-confirm");
        land(
            &mut rt,
            StartEvent::RestartFailed {
                failure: StartFailure::new(
                    Cause::Startup(StartupFailure::Unidentified),
                    None,
                    None,
                ),
                stopped_old_server: false,
            },
        );
        assert!(find(&rt, "restart-server-dialog").is_some());
        assert!(!is_disabled(&rt, "restart-server-confirm"));
        assert!(!is_disabled(&rt, "restart-server-cancel"));
        assert!(find(&rt, "restart-server-error").is_some());
    }

    #[test]
    fn a_post_stop_restart_failure_arriving_before_recovering_stays_on_the_restarting_overlay() {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);

        rt.update(|window, _| window.open_restart_dialog());
        rt.frame(0.0);
        press(&mut rt, "restart-server-confirm");
        land(&mut rt, StartEvent::RestartStage(RestartStage::Stopping));
        land(&mut rt, StartEvent::RestartStage(RestartStage::Launching));

        // Failure arrives BEFORE ManagedEvent::Recovering has landed in the model:
        // because stopped_old_server is true, the overlay stays standing with the error rather
        // than reopening an interactive confirmation dialog over a dead Server.
        assert!(rt.state.model.connection().recoveries().next().is_none());
        land(
            &mut rt,
            StartEvent::RestartFailed {
                failure: StartFailure::new(Cause::Startup(StartupFailure::Exited), None, None),
                stopped_old_server: true,
            },
        );
        assert!(find(&rt, "restart-server-dialog").is_none());
        assert!(find(&rt, "reconnect-overlay").is_some());
        assert_eq!(text_of(&rt, "reconnect-title"), RESTARTING);
        assert_eq!(
            text_of(&rt, "reconnect-error"),
            "The server stopped before it was ready."
        );
        assert!(find(&rt, "reconnect-quit").is_some());
    }

    #[test]
    fn a_pre_stop_failure_after_stopping_stage_returns_to_the_dialog_and_forgets_new_instance_asked()
     {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);

        rt.update(|window, _| window.open_restart_dialog());
        rt.frame(0.0);
        press(&mut rt, "restart-server-confirm");
        land(&mut rt, StartEvent::RestartStage(RestartStage::Stopping));
        assert!(rt.state.model.connection().new_instance_asked());

        land(
            &mut rt,
            StartEvent::RestartFailed {
                failure: StartFailure::new(
                    Cause::Unexplained,
                    Some("old server refused stop".to_owned()),
                    None,
                ),
                stopped_old_server: false,
            },
        );
        assert!(find(&rt, "reconnect-overlay").is_none());
        assert!(find(&rt, "restart-server-dialog").is_some());
        assert!(find(&rt, "restart-server-error").is_some());
        assert!(!rt.state.model.connection().new_instance_asked());
    }

    #[test]
    fn restart_scenes_draw_their_expected_states() {
        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, "restart-confirm");
        assert_eq!(text_of(&rt, "restart-server-title"), TITLE);
        assert!(
            text_of(&rt, "restart-server-working").contains("will be interrupted"),
            "idle scene shows working sessions count"
        );
        assert!(!is_disabled(&rt, "restart-server-confirm"));

        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, "restart-confirm-remote");
        assert!(
            text_of(&rt, "restart-server-scope").contains("this machine"),
            "remote scene states it restarts this machine's server"
        );

        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, "restart-reading");
        assert!(is_disabled(&rt, "restart-server-confirm"));
        assert!(is_busy(&rt, "restart-server-confirm"));
        assert_eq!(
            element(&rt, "restart-server-confirm").label.as_deref(),
            Some(READING)
        );
        assert!(is_disabled(&rt, "restart-server-cancel"));

        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, "restarting");
        assert_eq!(text_of(&rt, "reconnect-title"), RESTARTING);
        assert!(find(&rt, "reconnect-scrim").is_some());
        assert!(element(&rt, "composer").inert);
    }
}
