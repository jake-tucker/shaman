//! The reconnect overlay: stands over a scrim across the whole window after the
//! 1-second grace when this machine's own Server is lost, keeping the panes
//! and any open sheet beneath it inert until the Server attaches again (spec E13).
//!
//! While the first attempt is under way it reads "Reconnecting to Shaman…" with
//! a spinner. Once an attempt has failed outright it grows to show the last
//! error in one plain sentence, "Show log" and "Quit", reached by Tab.

use rune::{El, Tx, col, el, rich, row, text};
use rune_kit::{Button, Kit, Spinner};
use shaman_client_model::events::RecoveryFailure;
use shaman_managed_client::StartupFailure;

use crate::start::Cause;
use crate::whole_window::{self, ServerStanding};
use crate::window::Window;

/// What the reconnect overlay reads while this machine's Server is lost.
pub(crate) const RECONNECTING: &str = "Reconnecting to Shaman…";

/// What the reconnect overlay reads while this machine's Server is being
/// restarted at the reader's request, with no grace.
pub(crate) const RESTARTING: &str = "Restarting Shaman…";

/// Maximum width of the reconnect card, in points.
const CARD_WIDTH: f32 = 440.0;

/// One plain sentence in the desktop window's own words explaining why a
/// recovery attempt failed outright, reusing [`whole_window::cause`] (including
/// development-build wording where building both executables together applies).
pub(crate) fn failure_sentence(failure: RecoveryFailure, development: bool) -> String {
    let startup = match failure {
        RecoveryFailure::Unidentified => StartupFailure::Unidentified,
        RecoveryFailure::Unlaunchable => StartupFailure::Unlaunchable,
        RecoveryFailure::Exited => StartupFailure::Exited,
        RecoveryFailure::TimedOut => StartupFailure::TimedOut,
        RecoveryFailure::ReportedFailed => StartupFailure::ReportedFailed,
        RecoveryFailure::StreamsDidNotOpen => StartupFailure::StreamsDidNotOpen,
        RecoveryFailure::WireDiffers => StartupFailure::WireDiffers,
        RecoveryFailure::Unreachable => return "The server couldn't be reached.".to_owned(),
    };
    whole_window::cause(&Cause::Startup(startup), development)
}

impl Window {
    /// Whether the reconnect overlay stands over the window: attached to its
    /// Server's panes, either restarting this machine's Server (with no grace)
    /// or with this machine's own Server lost past its 1-second grace, unless an
    /// update's apply, which stops that Server, stands its own overlay.
    pub(crate) fn reconnect_overlay_open(&self) -> bool {
        matches!(self.server, ServerStanding::Attached)
            && !self.applying_overlay_open()
            && (self.restart.restarting || self.model.connection().local_loss_presented())
    }

    /// Reveals the Channel's `server.log` in the platform's file manager, when
    /// one is known.
    pub(crate) fn reveal_server_log(&mut self, tx: &mut Tx) {
        if let Some(log) = self.server_log.clone() {
            self.services.files.reveal(tx, &log);
        }
    }
}

/// Pushes the reconnect overlay's scrim and dialog into `layer` when this
/// machine's own Server is lost past its 1-second grace. Must be called last in
/// `layer` so it stands above both the panes and any sheet (such as the Diff
/// Sheet) that was open when the Server was lost, making them inert beneath it.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    if !window.reconnect_overlay_open() {
        return;
    }
    let c = &kit.c;
    let (title, dialog_label) = if window.restart.restarting {
        (RESTARTING, "Restarting Shaman")
    } else {
        (RECONNECTING, "Reconnecting to Shaman")
    };
    let heading = row()
        .key("reconnect-heading")
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .center_y()
        .child(Spinner::new().size(14.0).color(c.icon_muted).build(kit))
        .child(
            text(title)
                .key("reconnect-title")
                .font(kit.ty.body_medium)
                .color(c.text_base),
        );

    let mut content = col()
        .key("reconnect-overlay")
        .role("alertdialog")
        .label(dialog_label)
        .w_full()
        .max_w(CARD_WIDTH)
        .min_w(0.0)
        .padding(20.0)
        .gap(12.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .token_motion(kit.motion.overlay)
        .child(heading);

    let error_sentence = window
        .model
        .connection()
        .local_recovery_error()
        .map(|failure| failure_sentence(failure, window.development))
        .or_else(|| {
            window
                .restart
                .overlay_error
                .as_ref()
                .map(|failure| whole_window::cause(&failure.cause, window.development))
        });
    if let Some(sentence) = error_sentence {
        let (said, spans) = whole_window::prose(&sentence);
        content = content.child(
            rich(said, spans)
                .key("reconnect-error")
                .font(kit.ty.body)
                .color(c.text_muted)
                .wrap()
                .selectable(true),
        );
        let mut buttons = row().key("reconnect-actions").gap(8.0);
        if window.server_log.is_some() {
            buttons = buttons.child(
                Button::new("Show log")
                    .on_press_tx(Window::reveal_server_log)
                    .build(kit)
                    .key("reconnect-show-log"),
            );
        }
        buttons = buttons.child(
            Button::new("Quit")
                .on_press_tx(Window::quit)
                .build(kit)
                .key("reconnect-quit"),
        );
        content = content.child(buttons);
    }

    let card = kit.elevate(content, &kit.elevation.overlay).modal_trap();

    layer.push(
        el().key("reconnect-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .token_motion(kit.motion.overlay)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("reconnect-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(24.0)
            .center()
            .child(card),
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rune::{Key, KeyEvent, Mods, Runtime};
    use shaman_client_model::events::{ManagedEvent, RecoveryStatus, SessionEvent};
    use shaman_client_runtime::{RuntimeEvent, RuntimeRequest, RuntimeTimings};
    use shaman_protocol::{AppearanceMode, Outlook, SessionId, SessionReference, SessionRevision};

    use super::*;
    use crate::diff_sheet::{DIFF_SHEET_CLOSE_KEY, DIFF_SHEET_KEY, DIFF_SHEET_LAYOUT_KEY};
    use crate::fixtures;
    use crate::platform::Platform;
    use crate::run::Ask;
    use crate::testing::{
        Opened, Opening, answered_as, asked, element, find, hand, land, pose, press, running,
        running_as, server, settings, text_of,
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

    fn recovering(attempt: u32) -> ManagedEvent {
        ManagedEvent::Recovering(RecoveryStatus {
            attempt,
            retry_in: Duration::from_millis(50),
            unreachable: None,
        })
    }

    fn primary_chord(platform: Platform, ch: char) -> KeyEvent {
        let mods = match platform {
            Platform::Mac => Mods {
                cmd: true,
                ..Mods::default()
            },
            Platform::Windows | Platform::Linux => Mods {
                ctrl: true,
                ..Mods::default()
            },
        };
        KeyEvent {
            key: Key::Command(ch),
            mods,
        }
    }

    #[test]
    fn overlay_stands_only_after_the_one_second_grace_and_leaves_on_reattach() {
        assert_eq!(
            RuntimeTimings::default().reconnect_grace,
            Duration::from_secs(1),
            "the default reconnect grace is 1 second"
        );
        let Opened { mut rt, .. } = Opening::new().open();
        let mut replies = running(&mut rt);
        let _ = asked(&mut replies);

        // Losing the local Server asks the runtime for a grace timer and draws no overlay yet.
        land(&mut rt, server(recovering(1)));
        assert!(find(&rt, "reconnect-overlay").is_none());
        assert!(find(&rt, "reconnect-scrim").is_none());
        let last_reply = std::iter::from_fn(|| replies.ready())
            .last()
            .expect("reply");
        assert!(
            last_reply
                .wants
                .as_ref()
                .is_some_and(|w| w.awaiting_grace.contains(&Outlook::Local)),
            "window asks the runtime to arm the 1-second grace for Outlook::Local"
        );

        // Reattaching before the grace elapses never flashes the overlay.
        land(&mut rt, answered_as(uuid::Uuid::nil()));
        assert!(find(&rt, "reconnect-overlay").is_none());

        // Losing the Server and letting the grace elapse puts the overlay over a scrim.
        land(&mut rt, server(recovering(1)));
        assert!(find(&rt, "reconnect-overlay").is_none());
        hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
        assert!(find(&rt, "reconnect-scrim").is_some());
        let overlay = element(&rt, "reconnect-overlay");
        assert_eq!(overlay.role, "alertdialog");
        assert_eq!(text_of(&rt, "reconnect-title"), RECONNECTING);
        assert!(find(&rt, "reconnect-error").is_none());
        assert!(find(&rt, "reconnect-show-log").is_none());
        assert!(find(&rt, "reconnect-quit").is_none());

        // Panes beneath the scrim are inert, and Esc does not dismiss the overlay.
        assert!(element(&rt, "composer").inert);
        assert!(element(&rt, "aside-toggle").inert);
        key(&mut rt, Key::Escape);
        assert!(find(&rt, "reconnect-overlay").is_some());

        // Reattaching takes the overlay down and restores the panes.
        land(&mut rt, answered_as(uuid::Uuid::nil()));
        assert!(find(&rt, "reconnect-overlay").is_none());
        assert!(find(&rt, "reconnect-scrim").is_none());
        assert!(!element(&rt, "composer").inert);
    }

    #[test]
    fn once_an_attempt_fails_outright_the_overlay_grows_to_error_show_log_and_quit_reached_by_tab()
    {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new().open();
        let _replies = running(&mut rt);

        land(&mut rt, server(recovering(1)));
        hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
        assert!(find(&rt, "reconnect-error").is_none());

        // An attempt fails outright: the overlay grows to the sentence, "Show log" and "Quit".
        land(
            &mut rt,
            server(ManagedEvent::RecoveryAttemptFailed(RecoveryFailure::Exited)),
        );
        land(&mut rt, server(recovering(2)));
        assert_eq!(
            text_of(&rt, "reconnect-error"),
            "The server stopped before it was ready."
        );
        let show_log = element(&rt, "reconnect-show-log");
        assert_eq!(show_log.role, "button");
        assert_eq!(show_log.label.as_deref(), Some("Show log"));
        let quit = element(&rt, "reconnect-quit");
        assert_eq!(quit.role, "button");
        assert_eq!(quit.label.as_deref(), Some("Quit"));

        // Focus enters the grown overlay on "Show log", and Tab cycles to "Quit" and back.
        assert_eq!(focused(&rt).as_deref(), Some("reconnect-show-log"));
        key(&mut rt, Key::Tab);
        assert_eq!(focused(&rt).as_deref(), Some("reconnect-quit"));
        key(&mut rt, Key::Tab);
        assert_eq!(focused(&rt).as_deref(), Some("reconnect-show-log"));

        // Esc still does nothing.
        key(&mut rt, Key::Escape);
        assert!(find(&rt, "reconnect-overlay").is_some());

        // Show log reveals the Channel's log and Quit quits the app.
        press(&mut rt, "reconnect-show-log");
        assert_eq!(recorded.revealed.borrow().len(), 1);
        assert!(recorded.revealed.borrow()[0].ends_with("server.log"));
        press(&mut rt, "reconnect-quit");
        assert_eq!(*recorded.quits.borrow(), 1);
    }

    #[test]
    fn on_reattach_the_open_session_stays_open_with_its_draft_and_unasked_restart_shows_in_notice_strip()
     {
        let Opened { mut rt, .. } = Opening::new().open();
        let first_instance = uuid::Uuid::new_v4();
        let _replies = running_as(&mut rt, first_instance);

        let session = fixtures::session();
        let reference = SessionReference::new(Outlook::Local, session.id);
        let mut snapshot = fixtures::snapshot(&session, "Stay in session");
        fixtures::conversation(&mut snapshot, 1);
        rt.update({
            let snapshot = snapshot.clone();
            move |window, _| fixtures::open(window, snapshot)
        });
        rt.frame(0.0);

        // Type a draft into the composer.
        press(&mut rt, "composer");
        rt.key(KeyEvent {
            key: Key::Text("unfinished prompt".to_owned()),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.composer.text, "unfinished prompt");

        // Lose the Server past grace, then reattach to an unasked new instance.
        land(&mut rt, server(recovering(1)));
        hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
        assert!(find(&rt, "reconnect-overlay").is_some());

        let second_instance = uuid::Uuid::new_v4();
        land(&mut rt, answered_as(second_instance));
        land(&mut rt, settings(AppearanceMode::System));
        // Fresh snapshot from the new Server.
        let mut fresh = snapshot;
        fresh.revision = SessionRevision(fresh.revision.0 + 1);
        hand(
            &mut rt,
            RuntimeEvent::Session(SessionEvent::snapshot(fresh)),
        );

        assert!(find(&rt, "reconnect-overlay").is_none());
        assert_eq!(rt.state.model.open().reference(), Some(&reference));
        assert_eq!(rt.state.composer.text, "unfinished prompt");
        assert_eq!(
            text_of(&rt, "notice-strip-text"),
            shaman_client_model::notice::SERVER_RESTARTED
        );

        // Dismiss the notice, then simulate a new instance this window DID ask for: no restart notice.
        press(&mut rt, "notice-strip-close");
        assert!(find(&rt, "notice-strip-text").is_none());
        rt.update(|window, _| window.note_new_instance_asked());
        land(&mut rt, server(recovering(1)));
        land(&mut rt, answered_as(uuid::Uuid::new_v4()));
        assert!(
            find(&rt, "notice-strip-text").is_none(),
            "an instance this window asked for raises no restart notice"
        );
    }

    #[test]
    fn a_sheet_open_when_the_server_is_lost_stays_beneath_the_scrim_inert_and_refills_on_reattach()
    {
        let Opened { mut rt, .. } = Opening::new().open();
        let mut replies = running_as(&mut rt, uuid::Uuid::new_v4());

        let session = fixtures::session();
        let reference = SessionReference::new(Outlook::Local, session.id);
        let mut snapshot = fixtures::snapshot(&session, "Sheet under reconnect");
        let (_, [_, _, edit]) = fixtures::worked(&mut snapshot);
        rt.update(move |window, _| {
            fixtures::open(window, snapshot);
            window.open_diff_sheet(edit);
        });
        rt.frame(0.0);
        let _ = asked(&mut replies);
        assert!(find(&rt, DIFF_SHEET_KEY).is_some());
        assert!(!element(&rt, DIFF_SHEET_CLOSE_KEY).inert);

        // Lose the local Server while the Diff Sheet is open and still loading its diff.
        land(&mut rt, server(recovering(1)));
        hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
        assert!(find(&rt, "reconnect-overlay").is_some());
        assert!(
            find(&rt, DIFF_SHEET_KEY).is_some(),
            "the open sheet stays mounted beneath the scrim"
        );
        assert!(
            element(&rt, DIFF_SHEET_CLOSE_KEY).inert,
            "the open sheet is inert beneath the scrim"
        );
        assert!(element(&rt, DIFF_SHEET_LAYOUT_KEY).inert);

        // Pressing Esc or attempting to press the sheet's close button does nothing while inert.
        key(&mut rt, Key::Escape);
        assert!(find(&rt, DIFF_SHEET_KEY).is_some());
        let (x, y) = rt.find(DIFF_SHEET_CLOSE_KEY).expect("close button rect");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(find(&rt, DIFF_SHEET_KEY).is_some());

        // Reattaching dismisses the overlay, leaves the sheet open, and asks for its diff afresh.
        let _ = asked(&mut replies);
        land(&mut rt, answered_as(uuid::Uuid::new_v4()));
        land(&mut rt, settings(AppearanceMode::System));
        let reasks = asked(&mut replies);
        assert!(
            reasks.iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::ReadFileChangeDiffs {
                    session,
                    activity_id,
                    ..
                }) if session == &reference && *activity_id == edit
            )),
            "reattach refills the open sheet's diffs: {reasks:?}"
        );
        assert!(find(&rt, "reconnect-overlay").is_none());
        assert!(find(&rt, DIFF_SHEET_KEY).is_some());
        assert!(!element(&rt, DIFF_SHEET_CLOSE_KEY).inert);
    }

    #[test]
    fn failure_sentence_reuses_window_prose_including_development_build_wording() {
        let all = [
            RecoveryFailure::Unidentified,
            RecoveryFailure::Unlaunchable,
            RecoveryFailure::Exited,
            RecoveryFailure::TimedOut,
            RecoveryFailure::ReportedFailed,
            RecoveryFailure::StreamsDidNotOpen,
            RecoveryFailure::WireDiffers,
            RecoveryFailure::Unreachable,
        ];
        for failure in all {
            for development in [false, true] {
                let sentence = failure_sentence(failure, development);
                assert!(sentence.ends_with('.'), "{failure:?}: {sentence}");
                assert!(!sentence.to_lowercase().contains("version"), "{sentence}");
                for term in ["Server", "Channel", "Client", "Session"] {
                    assert!(!sentence.contains(term), "{failure:?}: {sentence}");
                }
            }
        }
        assert!(
            failure_sentence(RecoveryFailure::WireDiffers, true).contains("scripts/desktop-dev.sh"),
            "development builds name the script that builds the app and its shaman together"
        );
        assert!(
            !failure_sentence(RecoveryFailure::WireDiffers, false)
                .contains("scripts/desktop-dev.sh"),
            "release builds do not name the development script"
        );
        assert_eq!(
            failure_sentence(RecoveryFailure::Unreachable, false),
            "The server couldn't be reached."
        );
    }

    #[test]
    fn chords_do_nothing_under_the_reconnect_overlay_with_no_sheet_or_picker_open() {
        for platform in Platform::ALL {
            let Opened { mut rt, .. } = Opening::new().open();
            let mut replies = running_as(&mut rt, uuid::Uuid::new_v4());
            rt.update(move |window, _| window.platform = platform);

            let first = fixtures::session();
            let first_ref = SessionReference::new(Outlook::Local, first.id);
            let snapshot = fixtures::snapshot(&first, "First session");
            rt.update({
                let first = first.clone();
                move |window, _| {
                    fixtures::listing(window, vec![fixtures::listed(&first, "First session")]);
                    fixtures::open(window, snapshot);
                }
            });
            rt.frame(0.0);
            let _ = asked(&mut replies);
            assert!(rt.state.model.diff_sheet().is_none());
            assert!(!rt.state.has_picker_open());

            // Put up the reconnect overlay with no sheet and no picker open.
            land(&mut rt, server(recovering(1)));
            hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
            let _ = asked(&mut replies);

            // Chords (New session, Open intervention, Open workspace picker) do nothing under the overlay.
            rt.key(primary_chord(platform, 'n'));
            rt.key(primary_chord(platform, 'i'));
            rt.key(primary_chord(platform, 'o'));
            rt.frame(0.0);
            assert_eq!(
                rt.state.model.open().reference(),
                Some(&first_ref),
                "{platform:?}: New session chord does nothing under the overlay"
            );
            assert!(
                !rt.state.has_picker_open(),
                "{platform:?}: Workspace picker chord does nothing under the overlay"
            );
            assert!(asked(&mut replies).is_empty());
        }
    }

    #[test]
    fn an_open_picker_dialog_stays_beneath_the_reconnect_scrim_and_inert() {
        let Opened { mut rt, .. } = Opening::new().open();
        let _replies = running(&mut rt);

        // Open the Workspace Picker, then lose the Server past grace.
        rt.update(|window, _| window.open_workspace_picker());
        rt.frame(0.0);
        assert!(rt.state.has_picker_open());
        assert!(find(&rt, "workspace-picker-search").is_some());
        assert!(!element(&rt, "workspace-picker-search").inert);

        land(&mut rt, server(recovering(1)));
        hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));

        assert!(find(&rt, "reconnect-overlay").is_some());
        assert!(find(&rt, "workspace-picker-search").is_some());
        assert!(element(&rt, "workspace-picker-search").inert);

        // Reattaching clears the overlay and restores the picker beneath it.
        land(&mut rt, answered_as(uuid::Uuid::nil()));
        assert!(find(&rt, "reconnect-overlay").is_none());
        assert!(find(&rt, "workspace-picker-search").is_some());
        assert!(!element(&rt, "workspace-picker-search").inert);
    }

    #[test]
    fn a_notification_click_does_nothing_under_the_overlay_but_bring_the_window_forward() {
        for platform in Platform::ALL {
            let Opened {
                mut rt, recorded, ..
            } = Opening::new().open();
            let mut replies = running_as(&mut rt, uuid::Uuid::new_v4());
            rt.update(move |window, _| window.platform = platform);

            let first = fixtures::session();
            let second = fixtures::session();
            let first_ref = SessionReference::new(Outlook::Local, first.id);
            let second_ref = SessionReference::new(Outlook::Local, second.id);
            let mut snapshot = fixtures::snapshot(&first, "First session");
            let (_, [_, _, edit]) = fixtures::worked(&mut snapshot);
            rt.update({
                let first = first.clone();
                let second = second.clone();
                move |window, _| {
                    fixtures::listing(
                        window,
                        vec![
                            fixtures::listed(&first, "First session"),
                            fixtures::listed(&second, "Second session"),
                        ],
                    );
                    fixtures::open(window, snapshot);
                    window.open_diff_sheet(edit);
                }
            });
            rt.frame(0.0);
            let _ = asked(&mut replies);

            // Put up the reconnect overlay.
            land(&mut rt, server(recovering(1)));
            hand(&mut rt, RuntimeEvent::GraceElapsed(Outlook::Local));
            let _ = asked(&mut replies);

            // Clicking a Notification brings the window forward and does nothing else.
            rt.update({
                let second_ref = second_ref.clone();
                move |window, _| window.notification_clicked(second_ref)
            });
            rt.frame(0.0);
            assert_eq!(*recorded.brought_forward.borrow(), 1);
            assert_eq!(
                rt.state.model.open().reference(),
                Some(&first_ref),
                "{platform:?}: does not switch sessions under the overlay"
            );
            assert!(
                find(&rt, DIFF_SHEET_KEY).is_some(),
                "{platform:?}: does not close the sheet under the overlay"
            );
            assert!(asked(&mut replies).is_empty());

            // Once reattached, a Notification click brings the window forward, closes the sheet, and opens the target.
            land(&mut rt, answered_as(uuid::Uuid::new_v4()));
            let _ = asked(&mut replies);
            rt.update({
                let second_ref = second_ref.clone();
                move |window, _| window.notification_clicked(second_ref)
            });
            rt.frame(0.0);
            assert_eq!(*recorded.brought_forward.borrow(), 2);
            assert!(find(&rt, DIFF_SHEET_KEY).is_none());
            assert_eq!(rt.state.model.open().route(), Some(&second_ref));
        }
    }

    #[test]
    fn reconnect_scenes_draw_their_expected_states() {
        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, "reconnecting");
        assert_eq!(text_of(&rt, "reconnect-title"), RECONNECTING);
        assert!(find(&rt, "reconnect-error").is_none());

        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, "reconnecting-failed");
        assert_eq!(text_of(&rt, "reconnect-title"), RECONNECTING);
        assert_eq!(
            text_of(&rt, "reconnect-error"),
            "The server stopped before it was ready."
        );
        assert!(find(&rt, "reconnect-show-log").is_some());
        assert!(find(&rt, "reconnect-quit").is_some());

        let Opened { mut rt, .. } = Opening::new().open();
        pose(&mut rt, "reconnecting-over-sheet");
        assert!(find(&rt, "reconnect-overlay").is_some());
        assert!(find(&rt, DIFF_SHEET_KEY).is_some());
        assert!(element(&rt, DIFF_SHEET_CLOSE_KEY).inert);
    }

    #[test]
    fn a_notification_click_in_a_whole_window_state_only_brings_the_window_forward() {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new().open();
        let target = SessionReference::new(Outlook::Local, SessionId::new());
        rt.update(move |window, _| window.notification_clicked(target));
        rt.frame(0.0);
        assert_eq!(*recorded.brought_forward.borrow(), 1);
        assert!(rt.state.model.open().route().is_none());
    }
}
