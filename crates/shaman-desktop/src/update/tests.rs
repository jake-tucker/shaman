//! The software update as the window draws it, what the reader's acts ask of this machine's Server for it, and how
//! the window follows an apply to the new build or back.

use std::time::Duration;

use rune::{Key as RuneKey, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_model::update::{JournalReading, UpdateAnswer, UpdateAsk};
use shaman_client_runtime::{Replies, RuntimeEvent, RuntimeRequest};
use shaman_managed_client::AnotherRelease;
use shaman_protocol::update::{
    ApplyJournal, ApplyPhase, InstallKind, ReleaseNoteEntry, ReleaseNotesResponse,
    UpdateEligibility, UpdateSnapshot, UpdateState,
};
use shaman_protocol::{Health, LifecycleState, ServerIdentity, SessionTimestamp};

use super::band::{PILL_KEY, POPOVER_WIDTH};
use super::sheet::{RAIL_WIDTH, SHEET_WIDTH};
use super::{Surface, UPDATED};
use crate::fixtures::update::{
    self as fixture, CURRENT, TARGET, available, downloading, failed, manual, notes, ready,
    snapshot,
};
use crate::os::Recorded;
use crate::palette::PALETTE_BUTTON_KEY;
use crate::run::{Ask, Desktop};
use crate::start::StartEvent;
use crate::testing::{
    Opened, asked, element, find, hand, land, opened, press, rect, running, server, text_of,
};
use crate::window::Window;

/// A window attached to its Server, with what it asks of its run and of the OS.
struct Attached {
    rt: Runtime<Window>,
    replies: Replies<Desktop>,
    recorded: Recorded,
}

fn attached() -> Attached {
    let Opened {
        mut rt, recorded, ..
    } = opened();
    let replies = running(&mut rt);
    Attached {
        rt,
        replies,
        recorded,
    }
}

impl Attached {
    /// The updater pushing how it stands.
    fn stands(&mut self, snapshot: UpdateSnapshot) {
        land(
            &mut self.rt,
            server(ManagedEvent::UpdateStatus(Box::new(snapshot))),
        );
    }

    /// What the window asked of the updater since last asked.
    fn update_asks(&mut self) -> Vec<UpdateAsk> {
        asked(&mut self.replies)
            .into_iter()
            .filter_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::Update(ask)) => Some(ask),
                _ => None,
            })
            .collect()
    }

    /// What one of the window's asks of the updater came to.
    fn answer(&mut self, answer: UpdateAnswer) {
        hand(&mut self.rt, RuntimeEvent::Update(answer));
    }

    /// The release notes the window asked for, read.
    fn notes_read(&mut self) {
        self.answer(UpdateAnswer::ReleaseNotes {
            target: TARGET.to_owned(),
            notes: Ok(notes()),
        });
    }

    fn key(&mut self, key: RuneKey) {
        self.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        self.rt.frame(0.0);
    }

    fn quits(&self) -> usize {
        *self.recorded.quits.borrow()
    }

    /// An apply of the staged release asked for and confirmed, its helper at `phase`.
    fn applying(&mut self, phase: ApplyPhase) {
        self.applying_over(InstallKind::Desktop, phase);
    }

    /// An apply of the staged release over an install of `kind` asked for and confirmed, its helper at `phase`.
    fn applying_over(&mut self, kind: InstallKind, phase: ApplyPhase) {
        self.stands(UpdateSnapshot {
            install_kind: kind,
            ..snapshot(ready())
        });
        self.rt.update(|window, _| window.open_update_confirm());
        self.rt.frame(0.0);
        press(&mut self.rt, "update-confirm-apply");
        assert!(self.update_asks().contains(&UpdateAsk::Apply));
        self.answer(UpdateAnswer::Applying);
        self.answer(UpdateAnswer::Journal(Box::new(JournalReading {
            journal: Some(ApplyJournal {
                install_kind: kind,
                ..fixture::journal(phase)
            }),
            helper_running: true,
        })));
    }
}

/// This machine's Server answering as `instance` of `build`.
fn answered_as_build(instance: uuid::Uuid, build: &str) -> StartEvent {
    server(ManagedEvent::Connected(
        Health::new(
            ServerIdentity {
                instance_id: instance,
                pid: 2,
                protocol_version: shaman_protocol::PROTOCOL_VERSION,
                build_identity: build.to_owned(),
            },
            LifecycleState::Ready,
        )
        .with_onboarded(true),
    ))
}

fn present(rt: &Runtime<Window>, key: &str) -> bool {
    find(rt, key).is_some()
}

/// The choices of the settings card's `updates.mode` Setting row, in order.
fn mode_choices(rt: &Runtime<Window>) -> Vec<(String, String)> {
    (0..3)
        .map(|i| {
            let key = crate::settings::row_segment_key("updates.mode", i);
            (key.clone(), text_of(rt, &key))
        })
        .collect()
}

/// Presses the settings card's `updates.mode` segment saying `words`.
fn press_choice(rt: &mut Runtime<Window>, words: &str) {
    let (key, _) = mode_choices(rt)
        .into_iter()
        .find(|(_, text)| text == words)
        .unwrap_or_else(|| panic!("no choice says {words:?}"));
    press(rt, &key);
}

#[test]
fn the_pill_says_what_the_updater_has_to_tell_beside_the_palette_button() {
    let mut window = attached();
    let says = |window: &mut Attached, state: UpdateState| {
        window.stands(snapshot(state));
        find(&window.rt, PILL_KEY).map(|_| text_of(&window.rt, "update-pill-words"))
    };
    assert_eq!(says(&mut window, ready()), Some(format!("Update {TARGET}")));
    let pill = rect(&window.rt, PILL_KEY);
    let palette = rect(&window.rt, PALETTE_BUTTON_KEY);
    assert!(
        pill.right() <= palette.x && palette.x - pill.right() < 16.0,
        "the pill stands directly before the palette's button: {pill:?} {palette:?}"
    );
    assert!(
        (pill.y + pill.h / 2.0 - (palette.y + palette.h / 2.0)).abs() < 1.0,
        "on the band's line"
    );
    assert_eq!(says(&mut window, available()), Some(format!("v{TARGET}")));
    assert_eq!(
        says(&mut window, manual()),
        Some(format!("v{TARGET} · manual"))
    );
    assert_eq!(says(&mut window, downloading(42)), Some("42%".to_owned()));
    assert_eq!(
        says(
            &mut window,
            UpdateState::Verifying {
                release: fixture::release()
            }
        ),
        Some("Verifying".to_owned())
    );
    assert_eq!(
        says(&mut window, failed()),
        Some("Update failed".to_owned())
    );
    let element = element(&window.rt, PILL_KEY);
    assert_eq!(element.role, "button");
    assert_eq!(
        element.label.as_deref(),
        Some("Software update: Update failed")
    );
}

#[test]
fn the_pill_stays_away_while_there_is_nothing_to_tell_or_the_reader_snoozed_the_release() {
    let mut window = attached();
    let mut passive_failure = failed();
    if let UpdateState::Failed { user_initiated, .. } = &mut passive_failure {
        *user_initiated = false;
    }
    for state in [
        UpdateState::UpToDate {
            checked_at: SessionTimestamp(1),
        },
        UpdateState::Checking,
        UpdateState::Idle {
            last_checked_at: None,
        },
        passive_failure,
    ] {
        window.stands(snapshot(state.clone()));
        assert!(!present(&window.rt, PILL_KEY), "{state:?}");
    }
    for eligibility in [
        UpdateEligibility::DevBuild,
        UpdateEligibility::NonLastingPath,
    ] {
        let mut never_checks = snapshot(ready());
        never_checks.eligibility = eligibility.clone();
        window.stands(never_checks);
        assert!(!present(&window.rt, PILL_KEY), "{eligibility:?}");
    }
    let mut snoozed = snapshot(ready());
    snoozed.snoozed_version = Some(TARGET.to_owned());
    window.stands(snoozed);
    assert!(!present(&window.rt, PILL_KEY));
}

#[test]
fn the_pill_drops_a_scrim_free_popover_beneath_it_that_esc_and_the_pill_take_away() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    window.update_asks();
    press(&mut window.rt, PILL_KEY);
    assert_eq!(window.rt.state.update.surface, Surface::Popover);
    assert_eq!(
        window.update_asks(),
        vec![UpdateAsk::ReleaseNotes(TARGET.to_owned())],
        "opening it reads the release's notes"
    );
    window.notes_read();
    let popover = rect(&window.rt, "update-popover");
    let pill = rect(&window.rt, PILL_KEY);
    assert_eq!(popover.w, POPOVER_WIDTH);
    assert!(popover.y >= pill.bottom(), "{popover:?} beneath {pill:?}");
    assert!(
        (popover.right() - pill.right()).abs() < 1.0,
        "right-aligned"
    );
    assert!(!present(&window.rt, "update-sheet-scrim"));
    assert_eq!(
        text_of(&window.rt, "update-popover-title"),
        format!("Shaman {TARGET}")
    );
    assert!(present(&window.rt, "update-verified"));
    assert_eq!(
        text_of(&window.rt, "update-popover-notes-skipped"),
        "+ 1 skipped version"
    );
    assert!(present(&window.rt, "update-popover-update"));
    assert!(present(&window.rt, "update-popover-snooze"));

    window.key(RuneKey::Escape);
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
    press(&mut window.rt, PILL_KEY);
    assert_eq!(window.rt.state.update.surface, Surface::Popover);
    press(&mut window.rt, PILL_KEY);
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
}

#[test]
fn the_popover_snoozes_downloads_retries_and_copies_as_the_updater_stands() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    press(&mut window.rt, PILL_KEY);
    window.update_asks();
    press(&mut window.rt, "update-popover-snooze");
    assert_eq!(
        window.update_asks(),
        vec![UpdateAsk::Snooze(TARGET.to_owned())]
    );
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
    let mut snoozed = snapshot(ready());
    snoozed.snoozed_version = Some(TARGET.to_owned());
    window.answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Snooze(TARGET.to_owned()),
        snapshot: Box::new(snoozed),
    });
    assert!(
        !present(&window.rt, PILL_KEY),
        "snoozed, the pill stays away"
    );

    window.stands(snapshot(available()));
    press(&mut window.rt, PILL_KEY);
    window.update_asks();
    press(&mut window.rt, "update-popover-download");
    assert_eq!(window.update_asks(), vec![UpdateAsk::Stage]);
    window.answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Stage,
        snapshot: Box::new(snapshot(failed())),
    });
    assert_eq!(
        text_of(&window.rt, "update-popover-retry"),
        "Retry download"
    );
    press(&mut window.rt, "update-popover-retry");
    assert_eq!(
        window.update_asks(),
        vec![UpdateAsk::Stage],
        "a failed download is downloaded again"
    );

    window.rt.update(|window, _| window.close_update_surface());
    window.answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Stage,
        snapshot: Box::new(snapshot(manual())),
    });
    press(&mut window.rt, PILL_KEY);
    assert_eq!(
        text_of(&window.rt, "update-manual-command"),
        "brew upgrade shaman"
    );
    assert!(!present(&window.rt, "update-popover-update"));
    press(&mut window.rt, "update-manual-copy");
    assert_eq!(
        window.recorded.copied.borrow().as_slice(),
        ["brew upgrade shaman"]
    );
}

#[test]
fn the_full_release_notes_open_the_split_sheet_with_its_rail_and_no_card_of_this_machine() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    press(&mut window.rt, PILL_KEY);
    window.notes_read();
    press(&mut window.rt, "update-full-notes");
    assert_eq!(window.rt.state.update.surface, Surface::Sheet);
    let sheet = rect(&window.rt, "update-sheet");
    assert!(
        sheet.w <= SHEET_WIDTH && sheet.w > SHEET_WIDTH - 1.0,
        "{sheet:?}"
    );
    assert_eq!(rect(&window.rt, "update-sheet-rail").w, RAIL_WIDTH);
    assert!(
        rect(&window.rt, "update-sheet-left").right() <= rect(&window.rt, "update-sheet-rail").x
    );
    assert!(present(&window.rt, "update-sheet-scrim"));
    assert!(
        text_of(&window.rt, "update-sheet-version").contains(&format!("v{CURRENT} → v{TARGET}"))
    );
    assert!(text_of(&window.rt, "update-sheet-install").contains("Desktop app · stable track"));
    assert!(present(&window.rt, "update-check-0"));
    assert!(present(&window.rt, "update-sheet-notes-release-0.6.0"));
    assert!(present(&window.rt, "update-sheet-notes-release-0.5.4"));
    assert!(present(&window.rt, "update-sheet-update"));
    assert!(present(&window.rt, "update-sheet-snooze"));
    assert!(
        crate::testing::within(&window.rt, "update-sheet")
            .iter()
            .all(|element| element.text.as_deref() != Some("This machine")),
        "scope and working turns are the confirmation's alone"
    );
    press(&mut window.rt, "update-github-notes");
    assert_eq!(
        window.recorded.opened.borrow().as_slice(),
        [notes().release_url]
    );
    window.key(RuneKey::Escape);
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
}

#[test]
fn the_confirmation_says_its_scope_and_the_working_turns_it_interrupts_and_applies_on_return() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    press(&mut window.rt, PILL_KEY);
    window.update_asks();
    press(&mut window.rt, "update-popover-update");
    assert_eq!(window.rt.state.update.surface, Surface::Confirming);
    assert_eq!(window.update_asks(), vec![UpdateAsk::ReadLocalWork]);
    window.answer(UpdateAnswer::LocalWork(Some(vec![
        "Refactor transport".to_owned(),
    ])));
    assert!(rect(&window.rt, "update-confirm").w <= 460.0);
    assert_eq!(
        text_of(&window.rt, "update-confirm-title"),
        format!("Update Shaman to {TARGET}")
    );
    assert_eq!(
        text_of(&window.rt, "update-confirm-scope"),
        "This updates and restarts Shaman on this machine. Every session is kept."
    );
    assert_eq!(
        text_of(&window.rt, "update-confirm-working"),
        "1 session on this machine has a working turn and will be interrupted."
    );
    assert_eq!(
        text_of(&window.rt, "update-confirm-session-0"),
        "· Refactor transport"
    );
    assert!(present(&window.rt, "update-confirm-cancel"));

    press(&mut window.rt, "update-confirm-cancel");
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
    window.rt.update(|window, _| window.open_update_confirm());
    window.rt.frame(0.0);
    window.update_asks();
    window.key(RuneKey::Enter);
    assert_eq!(
        window.update_asks(),
        vec![UpdateAsk::Apply, UpdateAsk::ReadJournal]
    );
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
    assert!(present(&window.rt, "update-applying"));
}

#[test]
fn the_applying_overlay_says_the_helpers_phase_and_stands_in_for_the_reconnect_overlay() {
    let mut window = attached();
    window.applying(ApplyPhase::Replacing);
    assert_eq!(
        text_of(&window.rt, "update-applying-title"),
        format!("Updating Shaman to {TARGET}…")
    );
    assert_eq!(
        text_of(&window.rt, "update-applying-step"),
        "Replacing installed binaries…"
    );
    assert_eq!(
        text_of(&window.rt, "update-applying-reassurance"),
        format!(
            "If v{TARGET} fails to start, Shaman restores v{CURRENT} and its session database."
        )
    );
    assert!(
        !present(&window.rt, PILL_KEY),
        "nothing else of the update stands"
    );
    // The helper stopped the Server: its loss outlives its grace, and the apply's overlay stands for it.
    land(
        &mut window.rt,
        server(ManagedEvent::Recovering(
            shaman_managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            },
        )),
    );
    hand(
        &mut window.rt,
        RuntimeEvent::GraceElapsed(shaman_protocol::Outlook::Local),
    );
    assert!(window.rt.state.model.connection().local_loss_presented());
    assert!(!present(&window.rt, "reconnect-overlay"));
    assert!(present(&window.rt, "update-applying"));
    window.answer(UpdateAnswer::Journal(Box::new(JournalReading {
        journal: Some(fixture::journal(ApplyPhase::RollingBack)),
        helper_running: true,
    })));
    assert_eq!(
        text_of(&window.rt, "update-applying-step"),
        format!("v{TARGET} failed to start; restoring v{CURRENT}…")
    );
}

#[test]
fn the_new_build_answering_quits_the_window_and_one_still_open_later_offers_quit() {
    let mut window = attached();
    window.applying(ApplyPhase::Starting);
    window
        .rt
        .update(|window, _| window.timings.update_quit_fallback = Duration::from_millis(50));
    land(
        &mut window.rt,
        answered_as_build(uuid::Uuid::new_v4(), "shaman-build-v2:test"),
    );
    assert_eq!(window.quits(), 1, "it quits through the Quit path");
    assert!(present(&window.rt, "update-applying"));
    assert!(!present(&window.rt, "update-applying-quit"));
    window.rt.frame(0.03);
    assert!(!present(&window.rt, "update-applying-quit"));
    window.rt.frame(0.03);
    window.rt.frame(0.0);
    assert_eq!(text_of(&window.rt, "update-applying-title"), UPDATED);
    press(&mut window.rt, "update-applying-quit");
    assert_eq!(window.quits(), 2);
}

#[test]
fn the_window_still_open_names_the_version_it_quit_for_whatever_the_new_build_says_since() {
    let mut window = attached();
    window.applying(ApplyPhase::Starting);
    window
        .rt
        .update(|window, _| window.timings.update_quit_fallback = Duration::from_millis(50));
    land(
        &mut window.rt,
        answered_as_build(uuid::Uuid::new_v4(), "shaman-build-v2:test"),
    );
    assert_eq!(window.quits(), 1);
    // The new build's updater says it is up to date, which lets the apply go.
    window.stands(UpdateSnapshot {
        current_version: TARGET.to_owned(),
        ..snapshot(UpdateState::UpToDate {
            checked_at: SessionTimestamp(1),
        })
    });
    window.rt.frame(0.0);
    window.rt.frame(0.06);
    window.rt.frame(0.0);
    assert_eq!(text_of(&window.rt, "update-applying-title"), UPDATED);
    let said = text_of(&window.rt, "update-applying-step");
    assert!(
        said.contains(&format!("Shaman {TARGET} is installed")),
        "{said}"
    );
}

#[test]
fn the_new_build_answering_before_the_journal_is_read_hands_over_once_it_is() {
    for (kind, quits) in [(InstallKind::Desktop, 1), (InstallKind::Bare, 0)] {
        let mut window = attached();
        window.stands(UpdateSnapshot {
            install_kind: kind,
            ..snapshot(ready())
        });
        land(
            &mut window.rt,
            answered_as_build(uuid::Uuid::new_v4(), "shaman-build-v1:test"),
        );
        // The Server is lost and answers as the new build, both heard before the journal is read.
        land(
            &mut window.rt,
            server(ManagedEvent::Recovering(RecoveryStatus {
                attempt: 1,
                retry_in: Duration::ZERO,
                unreachable: None,
            })),
        );
        land(
            &mut window.rt,
            answered_as_build(uuid::Uuid::new_v4(), "shaman-build-v2:test"),
        );
        assert_eq!(
            window.quits(),
            0,
            "{kind:?}: no apply was watched to hand over from"
        );
        window.answer(UpdateAnswer::Journal(Box::new(JournalReading {
            journal: Some(ApplyJournal {
                install_kind: kind,
                target_identity: Some("shaman-build-v2:test".to_owned()),
                ..fixture::journal(ApplyPhase::Starting)
            }),
            helper_running: true,
        })));
        window.rt.frame(0.0);
        assert_eq!(window.quits(), quits, "{kind:?}");
        assert_eq!(
            window.rt.state.model.update().apply().is_none(),
            kind == InstallKind::Bare,
            "{kind:?}: a bare install's apply is let go, the window staying on the new build"
        );
    }
}

#[test]
fn a_bare_installs_server_updated_under_the_window_leaves_it_open_on_the_new_build() {
    let mut window = attached();
    window.applying_over(InstallKind::Bare, ApplyPhase::Starting);
    land(
        &mut window.rt,
        answered_as_build(uuid::Uuid::new_v4(), "shaman-build-v2:test"),
    );
    assert_eq!(window.quits(), 0, "no helper opens this app again");
    assert!(window.rt.state.model.update().apply().is_none());
    assert!(!present(&window.rt, "update-applying"));

    // Nor does one speaking another wire close it: the window says which side to update, as ever.
    let mut window = attached();
    window.applying_over(InstallKind::Bare, ApplyPhase::Starting);
    land(
        &mut window.rt,
        StartEvent::AnotherRelease(AnotherRelease::Updated),
    );
    assert_eq!(window.quits(), 0);
}

#[test]
fn a_new_build_speaking_another_wire_quits_the_window_where_it_watched_the_apply() {
    let mut window = attached();
    window.applying(ApplyPhase::Starting);
    land(
        &mut window.rt,
        StartEvent::AnotherRelease(AnotherRelease::Updated),
    );
    assert_eq!(window.quits(), 1);
    assert!(present(&window.rt, "update-applying"));

    // With no apply watched, the window stands saying which side to update, as ever.
    let mut unwatched = attached();
    land(
        &mut unwatched.rt,
        StartEvent::AnotherRelease(AnotherRelease::Updated),
    );
    assert_eq!(unwatched.quits(), 0);
}

#[test]
fn a_rollback_reconnects_and_its_notice_shows_its_log_in_the_notice_strip() {
    let mut window = attached();
    window.applying(ApplyPhase::Starting);
    // The old build answers again, as another instance: the apply was rolled back.
    land(
        &mut window.rt,
        answered_as_build(uuid::Uuid::new_v4(), "shaman-build-v1:test"),
    );
    assert_eq!(window.quits(), 0);
    assert!(!present(&window.rt, "update-applying"));
    window.update_asks();
    let mut rolled_back = snapshot(UpdateState::UpToDate {
        checked_at: SessionTimestamp(2),
    });
    let notice = fixture::rollback();
    rolled_back.rollback_notice = Some(notice.clone());
    window.stands(rolled_back.clone());
    assert_eq!(
        window.update_asks(),
        vec![UpdateAsk::ClaimRollback(notice.id)]
    );
    window.answer(UpdateAnswer::RollbackClaimed {
        notice: notice.id,
        claimed: true,
    });
    assert_eq!(
        text_of(&window.rt, "notice-strip-text"),
        format!("Update to v{TARGET} failed and was rolled back to v{CURRENT}.")
    );
    assert_eq!(text_of(&window.rt, "notice-strip-action"), "Show log");
    press(&mut window.rt, "notice-strip-action");
    assert_eq!(
        window.recorded.revealed.borrow().as_slice(),
        std::slice::from_ref(&notice.log_path)
    );
    press(&mut window.rt, "notice-strip-close");
    assert!(!present(&window.rt, "notice-strip-text"));
    // Pushed again, it is claimed no more.
    window.stands(rolled_back);
    assert_eq!(window.update_asks(), Vec::new());
}

#[test]
fn a_rollback_is_claimed_only_once_the_window_can_show_its_notice() {
    let Opened { mut rt, .. } = opened();
    rt.update(|window, _| {
        let mut rolled_back = snapshot(UpdateState::UpToDate {
            checked_at: SessionTimestamp(2),
        });
        rolled_back.rollback_notice = Some(fixture::rollback());
        window.model.update_mut().hear(rolled_back);
        assert!(window.update_asks().is_empty(), "not attached");
        window.server = crate::whole_window::ServerStanding::Attached;
        assert_eq!(window.update_asks().len(), 1);
    });
}

#[test]
fn the_settings_card_heads_general_and_pins_updates_mode_without_a_second_row() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    window.rt.update(|window, tx| window.open_settings(tx));
    window.rt.frame(0.0);
    let card = rect(&window.rt, super::card::CARD_KEY);
    assert!(card.bottom() <= rect(&window.rt, crate::settings::SETTINGS_ROWS_KEY).y);
    assert_eq!(
        text_of(&window.rt, "settings-update-heading"),
        "Software update"
    );
    assert_eq!(
        text_of(&window.rt, "settings-update-version"),
        format!("Shaman v{CURRENT}")
    );
    assert_eq!(
        text_of(&window.rt, "settings-update-status"),
        format!("v{TARGET} ready to install")
    );
    assert!(text_of(&window.rt, "settings-update-facts").contains("/Applications/Shaman.app"));
    // `updates.mode` renders ONCE through the shared Setting row component as row 0 of General.
    let mode_row_key = crate::settings::row_key("updates.mode");
    assert_eq!(
        window
            .rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting && e.key.as_deref() == Some(mode_row_key.as_str()))
            .count(),
        1,
        "updates.mode renders exactly once via the shared Setting row component"
    );
    assert!(
        !present(&window.rt, "settings-update-mode"),
        "retired bespoke updates.mode container must not appear"
    );
    let choices: Vec<_> = mode_choices(&window.rt)
        .into_iter()
        .map(|(_, words)| words)
        .collect();
    assert_eq!(choices, ["Auto", "Check only", "Off"]);

    asked(&mut window.replies);
    press_choice(&mut window.rt, "Check only");
    let mutations: Vec<_> = asked(&mut window.replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting { mutation, .. }) => Some(*mutation),
            _ => None,
        })
        .collect();
    assert_eq!(
        mutations,
        vec![shaman_protocol::SettingMutation::UpdatesMode {
            value: Some(shaman_protocol::UpdateMode::CheckOnly)
        }]
    );
    // Pinning `updates.mode` shows the shared row's pinned dot and Reset control.
    assert!(present(
        &window.rt,
        &crate::settings::row_dot_key("updates.mode")
    ));
    assert!(present(
        &window.rt,
        &crate::settings::row_reset_key("updates.mode")
    ));

    // Pressing Reset takes the pin out.
    press(
        &mut window.rt,
        &crate::settings::row_reset_key("updates.mode"),
    );
    let resets: Vec<_> = asked(&mut window.replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::MutateSetting { mutation, .. }) => Some(*mutation),
            _ => None,
        })
        .collect();
    assert_eq!(
        resets,
        vec![shaman_protocol::SettingMutation::UpdatesMode { value: None }]
    );

    press(&mut window.rt, "settings-update-review");
    assert!(!window.rt.state.settings.is_open());
    assert_eq!(window.rt.state.update.surface, Surface::Sheet);
}

#[test]
fn the_settings_card_shows_inline_eligibility_failure_and_refusal_copy_and_scopes_review_to_newer_releases()
 {
    use shaman_protocol::update::UpdateEligibility;

    let mut window = attached();
    window.rt.update(|window, tx| window.open_settings(tx));
    window.rt.frame(0.0);

    // Dev build eligibility: shows inline DEV_BUILD copy, no "Review v…" button.
    let mut dev = snapshot(UpdateState::Idle {
        last_checked_at: None,
    });
    dev.eligibility = UpdateEligibility::DevBuild;
    window.stands(dev);
    assert!(
        present(&window.rt, super::card::NEVER_KEY),
        "DEV_BUILD inline copy renders"
    );
    assert!(
        !present(&window.rt, "settings-update-review"),
        "Review button never renders without a newer release"
    );

    // Non-lasting location eligibility: shows inline NON_LASTING copy.
    let mut non_lasting = snapshot(UpdateState::Idle {
        last_checked_at: None,
    });
    non_lasting.eligibility = UpdateEligibility::NonLastingPath;
    window.stands(non_lasting);
    assert!(
        present(&window.rt, super::card::NEVER_KEY),
        "NON_LASTING inline copy renders"
    );
    assert!(!present(&window.rt, "settings-update-review"));

    // Failed check with no newer release: shows inline failure copy and Retry check, no Review button.
    window.stands(snapshot(failed_check()));
    assert_eq!(
        text_of(&window.rt, super::card::FAILURE_KEY),
        "GitHub Releases could not be reached."
    );
    assert!(present(&window.rt, "settings-update-retry"));
    assert!(!present(&window.rt, "settings-update-review"));

    // Refusal from a check attempt renders inline in the card summary.
    window.update_asks();
    press(&mut window.rt, "settings-update-retry");
    assert_eq!(window.update_asks(), vec![UpdateAsk::Check]);
    window.answer(UpdateAnswer::Refused {
        ask: UpdateAsk::Check,
        message: "Updates are turned off.".to_owned(),
    });
    assert_eq!(
        text_of(&window.rt, super::card::REFUSAL_KEY),
        "Updates are turned off."
    );

    // Newer release available: "Review v<target>" appears and inline failure/never copy stay absent.
    window.stands(snapshot(ready()));
    assert_eq!(
        text_of(&window.rt, "settings-update-review"),
        format!("Review v{TARGET}")
    );
    assert!(!present(&window.rt, super::card::FAILURE_KEY));
    assert!(!present(&window.rt, super::card::NEVER_KEY));
}

#[test]
fn the_settings_card_checks_now_where_no_release_is_known() {
    let mut window = attached();
    window.stands(snapshot(UpdateState::UpToDate {
        checked_at: SessionTimestamp(1),
    }));
    window.rt.update(|window, tx| window.open_settings(tx));
    window.rt.frame(0.0);
    assert_eq!(text_of(&window.rt, "settings-update-status"), "Up to date");
    window.update_asks();
    press(&mut window.rt, "settings-update-check");
    assert_eq!(window.update_asks(), vec![UpdateAsk::Check]);
    assert!(present(&window.rt, "settings-update-checking"));
}

#[test]
fn the_palette_and_menu_bar_offer_the_software_update_whatever_the_pill_shows() {
    let mut window = attached();
    let mut snoozed = snapshot(ready());
    snoozed.snoozed_version = Some(TARGET.to_owned());
    window.stands(snoozed);
    assert!(!present(&window.rt, PILL_KEY));
    let mut opened = false;
    window
        .rt
        .update(|window, tx| opened = window.run_command(SemanticCommandId::UpdateOpen, tx));
    window.rt.frame(0.0);
    assert!(opened);
    assert_eq!(window.rt.state.update.surface, Surface::Sheet);
    window.rt.update(|window, _| window.close_update_surface());

    window.update_asks();
    window.rt.update(|window, tx| {
        assert!(window.run_command(SemanticCommandId::UpdateCheck, tx));
    });
    assert_eq!(window.update_asks(), vec![UpdateAsk::Check]);

    let menu = crate::menu_bar::build(&window.rt.state);
    let titles: Vec<_> = menu
        .iter()
        .filter_map(|entry| match entry {
            crate::menu_bar::MenuEntry::Item(item) => Some((item.id, item.title.clone())),
            crate::menu_bar::MenuEntry::Separator(_) => None,
        })
        .collect();
    assert!(titles.contains(&(SemanticCommandId::UpdateOpen, "Software update…".to_owned())));
    assert!(titles.contains(&(
        SemanticCommandId::UpdateCheck,
        "Check for updates".to_owned()
    )));
}

#[test]
fn the_window_spawns_the_apply_helper_itself_on_macos_alone() {
    assert_eq!(
        crate::run::apply_spawn(),
        if cfg!(target_os = "macos") {
            shaman_client_runtime::ApplySpawn::ByClient
        } else {
            shaman_client_runtime::ApplySpawn::ByServer
        }
    );
}

/// A check the reader asked for, failed before any release was found.
fn failed_check() -> UpdateState {
    UpdateState::Failed {
        phase: shaman_protocol::update::UpdateFailurePhase::Check,
        message: "GitHub Releases could not be reached.".to_owned(),
        retry_at: None,
        release: None,
        user_initiated: true,
        manual: None,
    }
}

#[test]
fn a_retry_downloads_again_what_failed_to_download_and_checks_again_what_failed_to_check() {
    let mut window = attached();
    window.stands(snapshot(failed()));
    window.rt.update(|window, tx| window.open_settings(tx));
    window.rt.frame(0.0);
    assert_eq!(
        text_of(&window.rt, "settings-update-status"),
        "The last download failed"
    );
    window.rt.update(|window, _| window.settings.close());
    window.rt.frame(0.0);
    press(&mut window.rt, PILL_KEY);
    window.update_asks();
    press(&mut window.rt, "update-popover-retry");
    assert_eq!(window.update_asks(), vec![UpdateAsk::Stage]);

    window.answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Stage,
        snapshot: Box::new(snapshot(failed_check())),
    });
    assert_eq!(text_of(&window.rt, "update-popover-retry"), "Retry check");
    press(&mut window.rt, "update-popover-retry");
    assert_eq!(window.update_asks(), vec![UpdateAsk::Check]);
    window.rt.update(|window, _| window.close_update_surface());
    window.answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Check,
        snapshot: Box::new(snapshot(failed_check())),
    });
    window.rt.update(|window, tx| window.open_settings(tx));
    window.rt.frame(0.0);
    assert_eq!(
        text_of(&window.rt, "settings-update-status"),
        "The last check failed"
    );
    assert!(present(&window.rt, "settings-update-retry"));
}

#[test]
fn with_no_release_newer_the_surfaces_name_the_version_running_and_offer_a_check() {
    let mut window = attached();
    window.stands(snapshot(failed_check()));
    press(&mut window.rt, PILL_KEY);
    assert_eq!(
        text_of(&window.rt, "update-popover-title"),
        format!("Shaman v{CURRENT}")
    );
    assert_eq!(
        text_of(&window.rt, "update-popover-standing"),
        "The last check failed"
    );
    assert!(!present(&window.rt, "update-popover-notes"));
    window.rt.update(|window, _| window.close_update_surface());

    window.stands(snapshot(UpdateState::UpToDate {
        checked_at: SessionTimestamp(1),
    }));
    window.rt.update(|window, tx| {
        window.run_command(SemanticCommandId::UpdateOpen, tx);
    });
    window.rt.frame(0.0);
    assert_eq!(text_of(&window.rt, "update-sheet-title"), "Software update");
    assert!(text_of(&window.rt, "update-sheet-version").contains(&format!("v{CURRENT}")));
    assert!(!text_of(&window.rt, "update-sheet-version").contains('→'));
    assert_eq!(text_of(&window.rt, "update-sheet-status"), "Up to date");
    assert!(present(&window.rt, "update-sheet-standing"));
    assert!(!present(&window.rt, "update-sheet-notes"));
    window.update_asks();
    press(&mut window.rt, "update-sheet-check");
    assert_eq!(window.update_asks(), vec![UpdateAsk::Check]);

    // A release no newer than the one running is no update to name either.
    window.stands(snapshot(UpdateState::Available {
        release: shaman_protocol::update::ReleaseSummary {
            version: CURRENT.to_owned(),
            ..fixture::release()
        },
        manual_only: None,
    }));
    assert_eq!(text_of(&window.rt, "update-sheet-title"), "Software update");
}

#[test]
fn the_sheet_opened_before_the_updater_has_said_says_it_is_reading_and_esc_takes_it_away() {
    let mut window = attached();
    assert!(window.rt.state.model.update().snapshot().is_none());
    window.rt.update(|window, tx| {
        window.run_command(SemanticCommandId::UpdateOpen, tx);
    });
    window.rt.frame(0.0);
    assert_eq!(
        text_of(&window.rt, "update-sheet-reading"),
        "Reading how updates stand…"
    );
    window.key(RuneKey::Escape);
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
    assert!(!present(&window.rt, "update-sheet"));
}

#[test]
fn review_under_the_reconnect_overlay_leaves_the_settings_view_open_and_opens_nothing() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    window.rt.update(|window, tx| window.open_settings(tx));
    land(
        &mut window.rt,
        server(ManagedEvent::Recovering(
            shaman_managed_client::RecoveryStatus {
                attempt: 1,
                retry_in: Duration::from_millis(50),
                unreachable: None,
            },
        )),
    );
    hand(
        &mut window.rt,
        RuntimeEvent::GraceElapsed(shaman_protocol::Outlook::Local),
    );
    assert!(window.rt.state.reconnect_overlay_open());
    window.rt.update(|window, _| window.open_update_sheet());
    assert!(window.rt.state.settings.is_open());
    assert_eq!(window.rt.state.update.surface, Surface::Closed);
}

#[test]
fn what_the_updater_is_asked_with_no_run_to_carry_it_is_asked_of_the_next_run() {
    let Opened { mut rt, .. } = opened();
    rt.update(|window, _| {
        // The Server went: its journal is to be read, with no run to read it.
        window.model.update_mut().server_lost();
        window.reply(Vec::new());
    });
    let mut replies = running(&mut rt);
    let asks: Vec<_> = asked(&mut replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::Update(ask)) => Some(ask),
            _ => None,
        })
        .collect();
    assert!(
        asks.contains(&UpdateAsk::ReadJournal),
        "the reading is kept for the run, never latched and lost: {asks:?}"
    );
}

#[test]
fn a_new_build_met_as_the_window_starts_again_quits_it_and_says_so_should_it_stay_open() {
    let mut window = attached();
    window.applying(ApplyPhase::Starting);
    window
        .rt
        .update(|window, _| window.timings.update_quit_fallback = Duration::from_millis(50));
    // The run fails as the helper has the Server down, and the reader starts again.
    land(
        &mut window.rt,
        StartEvent::Failed(crate::scenes::start_failure(crate::start::Cause::Lost)),
    );
    press(&mut window.rt, "try-again");
    assert!(!matches!(
        window.rt.state.server,
        crate::whole_window::ServerStanding::Attached
    ));
    land(
        &mut window.rt,
        StartEvent::AnotherRelease(AnotherRelease::Updated),
    );
    assert_eq!(window.quits(), 1);
    assert!(present(&window.rt, "update-applying"));
    window.rt.frame(0.06);
    window.rt.frame(0.0);
    assert_eq!(text_of(&window.rt, "update-applying-title"), UPDATED);
    assert!(present(&window.rt, "update-applying-quit"));
}

#[test]
fn the_window_waits_out_the_helper_before_offering_quit() {
    let timings = crate::whole_window::Timings::default();
    assert!(
        timings.update_quit_fallback > shaman_protocol::update::DESKTOP_WAIT,
        "the helper has given the window up by the time it says it is still open"
    );
}

#[test]
fn every_run_of_the_app_claims_a_rollback_as_the_same_claimant() {
    let config = crate::start::StartConfig::new(
        shaman_managed_client::ManagedClientConfig::new(std::env::temp_dir(), "debug").unwrap(),
        std::env::temp_dir().join("shaman"),
    );
    assert_eq!(config.clone().notice_claimant, config.notice_claimant);
}

fn joined_text(rt: &Runtime<Window>, key: &str) -> String {
    crate::testing::within(rt, key)
        .into_iter()
        .filter_map(|element| element.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn point_of_text_within(rt: &Runtime<Window>, key: &str, needle: &str) -> (f32, f32) {
    let element = crate::testing::within(rt, key)
        .into_iter()
        .find(|element| element.text.as_deref() == Some(needle))
        .unwrap_or_else(|| panic!("no element saying {needle:?} within {key:?}"));
    let [x, y, _, h] = element.rect;
    (x + 4.0, y + h / 2.0)
}

fn click_text_within(rt: &mut Runtime<Window>, key: &str, needle: &str) {
    let point = point_of_text_within(rt, key, needle);
    rt.pointer_down(point.0, point.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(point.0, point.1);
    rt.frame(0.0);
}

fn secondary_click_text_within(rt: &mut Runtime<Window>, key: &str, needle: &str) {
    let point = point_of_text_within(rt, key, needle);
    rt.secondary_down(point.0, point.1);
    rt.secondary_up(point.0, point.1);
    rt.frame(0.0);
}

#[test]
fn the_split_sheet_renders_markdown_safely_and_opens_or_copies_web_links() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    press(&mut window.rt, PILL_KEY);
    let commit_url = "https://github.com/jake-tucker/shaman/commit/abc1234";
    let image_url = "https://example.test/shot.png";
    let compare_url = "https://github.com/jake-tucker/shaman/compare/v0.5.3...v0.6.0";
    window.answer(UpdateAnswer::ReleaseNotes {
        target: TARGET.to_owned(),
        notes: Ok(ReleaseNotesResponse {
            entries: vec![ReleaseNoteEntry {
                version: TARGET.to_owned(),
                tag: format!("v{TARGET}"),
                published_at: Some(SessionTimestamp(1_764_806_400_000)),
                markdown: format!(
                    "### Features\n\
                     - **desktop**: Render `markdown` ([def5678]({commit_url}))\n\
                     - [abc1234]({commit_url})\n\
                     - [Bad](javascript:alert(1))\n\
                     - Raw <!-- secret --><span>hi</span> and \u{202E}clean&#x200B;text\n\n\
                     ![Shot]({image_url})"
                ),
            }],
            release_url: notes().release_url,
            compare_url: compare_url.to_owned(),
            truncated: true,
        }),
    });
    press(&mut window.rt, "update-full-notes");
    assert_eq!(window.rt.state.update.surface, Surface::Sheet);

    let shown = joined_text(&window.rt, "update-sheet-notes");
    for expected in [
        "Features",
        "desktop",
        "markdown",
        "def5678",
        "abc1234",
        "Bad",
        "Raw hi and cleantext",
        "Shot",
    ] {
        assert!(shown.contains(expected), "{expected:?} in:\n{shown}");
    }
    for forbidden in [
        "**desktop**",
        "`markdown`",
        "[def5678](",
        "Added",
        "secret",
        "<span>",
        "\u{202E}",
        "\u{200B}",
    ] {
        assert!(!shown.contains(forbidden), "{forbidden:?} in:\n{shown}");
    }
    assert!(
        crate::testing::within(&window.rt, "update-sheet-notes")
            .iter()
            .all(|element| element.role != "image"),
        "remote images are never fetched or drawn as broken image blocks"
    );

    click_text_within(&mut window.rt, "update-sheet-notes", "abc1234");
    assert_eq!(
        window.recorded.opened.borrow().as_slice(),
        [commit_url.to_owned()]
    );

    click_text_within(&mut window.rt, "update-sheet-notes", "Shot");
    assert_eq!(
        window.recorded.opened.borrow().as_slice(),
        [commit_url.to_owned(), image_url.to_owned()]
    );

    click_text_within(&mut window.rt, "update-sheet-notes", "Bad");
    assert_eq!(
        window.recorded.opened.borrow().as_slice(),
        [commit_url.to_owned(), image_url.to_owned()],
        "non-web links must not open"
    );

    secondary_click_text_within(&mut window.rt, "update-sheet-notes", "abc1234");
    let menu = window
        .rt
        .popup_menu()
        .expect("secondary press on a web link opens a copy menu");
    let copy_id = menu
        .entries()
        .iter()
        .find_map(|entry| match entry {
            rune::PopupEntry::Item(item) if item.title() == "Copy link" => {
                Some(item.id().to_owned())
            }
            _ => None,
        })
        .expect("menu offers Copy link");
    window
        .rt
        .resolve_popup(Some(&copy_id))
        .expect("resolve popup");
    window.rt.frame(0.0);
    assert_eq!(
        window.recorded.copied.borrow().as_slice(),
        [commit_url.to_owned()]
    );

    press(&mut window.rt, "update-sheet-notes-compare");
    assert_eq!(
        window.recorded.opened.borrow().as_slice(),
        [
            commit_url.to_owned(),
            image_url.to_owned(),
            compare_url.to_owned(),
        ]
    );

    let compare_at = window
        .rt
        .find("update-sheet-notes-compare")
        .expect("compare link");
    window.rt.secondary_down(compare_at.0, compare_at.1);
    window.rt.secondary_up(compare_at.0, compare_at.1);
    window.rt.frame(0.0);
    let compare_copy_id = window
        .rt
        .popup_menu()
        .expect("secondary press on compare link opens a copy menu")
        .entries()
        .iter()
        .find_map(|entry| match entry {
            rune::PopupEntry::Item(item) if item.title() == "Copy link" => {
                Some(item.id().to_owned())
            }
            _ => None,
        })
        .expect("compare menu offers Copy link");
    window
        .rt
        .resolve_popup(Some(&compare_copy_id))
        .expect("resolve compare popup");
    window.rt.frame(0.0);
    assert_eq!(
        window.recorded.copied.borrow().as_slice(),
        [commit_url.to_owned(), compare_url.to_owned()]
    );
}

#[test]
fn the_band_popover_renders_the_newest_releases_full_markdown_with_skipped_count() {
    let mut window = attached();
    window.stands(snapshot(ready()));
    press(&mut window.rt, PILL_KEY);
    let fifth_url = "https://github.com/jake-tucker/shaman/commit/5555555";
    window.answer(UpdateAnswer::ReleaseNotes {
        target: TARGET.to_owned(),
        notes: Ok(ReleaseNotesResponse {
            entries: vec![
                ReleaseNoteEntry {
                    version: TARGET.to_owned(),
                    tag: format!("v{TARGET}"),
                    published_at: Some(SessionTimestamp(1_764_806_400_000)),
                    markdown: format!(
                        "### Features\n\
                         - **one**: First item\n\
                         - Second item\n\
                         - Third item\n\
                         ### Fixes\n\
                         - Fourth item\n\
                         - [Fifth item]({fifth_url})"
                    ),
                },
                ReleaseNoteEntry {
                    version: "0.5.4".to_owned(),
                    tag: "v0.5.4".to_owned(),
                    published_at: None,
                    markdown: "### Fixes\n- Older release item".to_owned(),
                },
            ],
            release_url: notes().release_url,
            compare_url: notes().compare_url,
            truncated: false,
        }),
    });

    let shown = joined_text(&window.rt, "update-popover-notes");
    for expected in [
        "Features",
        "one: First item",
        "Fixes",
        "Fourth item",
        "Fifth item",
    ] {
        assert!(shown.contains(expected), "{expected:?} in:\n{shown}");
    }
    assert!(!shown.contains("**one**"), "{shown}");
    assert!(!shown.contains("Added"), "{shown}");
    assert!(
        !shown.contains("Older release item"),
        "popover shows only the newest release:\n{shown}"
    );
    assert_eq!(
        text_of(&window.rt, "update-popover-notes-skipped"),
        "+ 1 skipped version"
    );
    assert!(present(&window.rt, "update-full-notes"));

    click_text_within(&mut window.rt, "update-popover-notes", "Fifth item");
    assert_eq!(
        window.recorded.opened.borrow().as_slice(),
        [fifth_url.to_owned()]
    );
}
