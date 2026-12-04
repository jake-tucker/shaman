//! The software update as the window draws it, what the reader's acts ask of this machine's Server for it, and how
//! the window follows an apply to the new build or back.

use std::time::Duration;

use rune::{Key as RuneKey, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::events::ManagedEvent;
use shaman_client_model::update::{JournalReading, UpdateAnswer, UpdateAsk};
use shaman_client_runtime::{Replies, RuntimeEvent, RuntimeRequest};
use shaman_managed_client::AnotherRelease;
use shaman_protocol::update::{ApplyPhase, UpdateEligibility, UpdateSnapshot, UpdateState};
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
        self.stands(snapshot(ready()));
        self.rt.update(|window, _| window.open_update_confirm());
        self.rt.frame(0.0);
        press(&mut self.rt, "update-confirm-apply");
        assert!(self.update_asks().contains(&UpdateAsk::Apply));
        self.answer(UpdateAnswer::Applying);
        self.answer(UpdateAnswer::Journal(Box::new(JournalReading {
            journal: Some(fixture::journal(phase)),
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
    press(&mut window.rt, "update-popover-retry");
    assert_eq!(window.update_asks(), vec![UpdateAsk::Check]);

    window.rt.update(|window, _| window.close_update_surface());
    window.answer(UpdateAnswer::Standing {
        ask: UpdateAsk::Check,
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
    assert!(
        !present(&window.rt, &crate::settings::row_key("updates.mode")),
        "the generic rows never list updates.mode"
    );
    let auto = element(&window.rt, &super::card::mode_segment_key("auto"));
    assert_eq!(auto.role, "radio");
    assert_eq!(auto.label.as_deref(), Some("Auto"));
    for (value, words) in [("check_only", "Check only"), ("off", "Off")] {
        assert_eq!(
            element(&window.rt, &super::card::mode_segment_key(value))
                .label
                .as_deref(),
            Some(words)
        );
    }

    asked(&mut window.replies);
    press(&mut window.rt, &super::card::mode_segment_key("check_only"));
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

    press(&mut window.rt, "settings-update-review");
    assert!(!window.rt.state.settings.is_open());
    assert_eq!(window.rt.state.update.surface, Surface::Sheet);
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
