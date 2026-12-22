//! Headless tests for Unreachable Remote presentation and disabled/refused surfaces (spec E14).

use std::time::Duration;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::connection::unreachable_reason_actionable_in_full;
use shaman_client_model::entrance::{ClientEvent, ClientTransition};
use shaman_client_model::events::{ManagedEvent, RecoveryStatus};
use shaman_client_runtime::{Ask, RuntimeRequest};
use shaman_protocol::{
    ActivityStatus, ApprovalSubject, Origin, Prompt, PromptDelivery, PromptId, PromptOrder,
    PromptStatus, RelayAccount, RemoteStatus, SessionReference, SubagentTreeSnapshot,
    UnreachableReason, Workspace, WorkspaceListing, WorkspaceListingRevision, WorkspacePaths,
};

use super::*;
use crate::approval::APPROVAL_PANEL_KEY;
use crate::composer::queue::{card_cancel_key, card_edit_key, card_steer_key};
use crate::fixtures;
use crate::os::Recorded;
use crate::platform::Platform;
use crate::subagent::{SUBAGENT_BAR_STOP_KEY, SUBAGENT_PICKER_KEY, picker_stop_key};
use crate::testing::{Opening, asked, find, press, running, text_of};
use crate::window::Window;

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(0.1);
    }
}

fn is_disabled(rt: &Runtime<Window>, key: &str) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .is_some_and(|(_, node)| node.is_disabled())
}

fn primary_mods(platform: Platform) -> Mods {
    match platform {
        Platform::Mac => Mods {
            cmd: true,
            ..Mods::default()
        },
        Platform::Windows | Platform::Linux => Mods {
            ctrl: true,
            ..Mods::default()
        },
    }
}

fn open_remote_working_session() -> (
    Runtime<Window>,
    Recorded,
    shaman_client_runtime::Replies<crate::run::Desktop>,
    Origin,
    SessionReference,
) {
    let opened = Opening::new().open();
    let mut rt = opened.rt;
    let recorded = opened.recorded;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());
    let local = fixtures::session();
    let session = fixtures::session();
    let reference = SessionReference::new(remote.clone(), session.id);
    rt.update({
        let remote = remote.clone();
        let session = session.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            let now = w.session_clock.now();
            fixtures::listing_across(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
                vec![
                    (
                        Origin::Local,
                        vec![fixtures::listed_at(&local, "Local", now)],
                    ),
                    (
                        remote.clone(),
                        vec![fixtures::listed_at(&session, "Ship desktop release", now)],
                    ),
                ],
            );
            fixtures::landing_moved(w, remote);
            let mut snapshot = fixtures::snapshot(&session, "Ship desktop release");
            fixtures::still_working(&mut snapshot);
            snapshot.session.working_since = Some(shaman_protocol::SessionTimestamp(
                w.session_clock.now().0.saturating_sub(12_000),
            ));
            fixtures::open(w, snapshot);
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);
    (rt, recorded, replies, remote, reference)
}

fn mark_recovering(
    rt: &mut Runtime<Window>,
    origin: &Origin,
    reason: Option<UnreachableReason>,
    past_grace: bool,
) {
    let origin = origin.clone();
    rt.update(move |w, _| {
        w.model.sidebar_mut().mark_origin_recovering(origin.clone());
        let status = RecoveryStatus {
            attempt: 1,
            retry_in: Duration::from_millis(50),
            unreachable: reason,
        };
        let _ = w.apply(ClientEvent::Catalog {
            origin: origin.clone(),
            event: Box::new(ManagedEvent::Recovering(status)),
            moment: std::time::Instant::now(),
        });
        if past_grace {
            w.model.present_recovery_now(&origin);
        }
    });
    settle(rt);
}

fn mark_recovered(rt: &mut Runtime<Window>, origin: &Origin) {
    let origin = origin.clone();
    rt.update(move |w, _| {
        w.model.sidebar_mut().mark_origin_answering(&origin);
        let _ = w.apply(ClientEvent::Catalog {
            origin: origin.clone(),
            event: Box::new(ManagedEvent::RemoteRecovered),
            moment: std::time::Instant::now(),
        });
    });
    settle(rt);
}

#[test]
fn one_second_grace_hides_unreachable_until_elapsed_or_refused_act_and_try_again_becomes_trying() {
    let (mut rt, _, mut replies, remote, _) = open_remote_working_session();

    // Inside the 1-second grace: nothing unreachable is drawn in the band or over the composer.
    mark_recovering(&mut rt, &remote, None, false);
    assert!(
        find(&rt, "band-unreachable").is_none(),
        "band stays quiet inside 1-second grace"
    );
    assert!(
        find(&rt, UNREACHABLE_LINE_KEY).is_none(),
        "standing unreachable line stays hidden inside 1-second grace"
    );

    rt.update(|w, _| w.reply(Vec::new()));
    let _ = asked(&mut replies);

    // An act refused inside the grace shows the standing line and band badge at once.
    rt.update(|w, _| {
        w.composer.text = "Keep going".to_owned();
        w.composed();
        w.submit(PromptDelivery::Queue);
    });
    settle(&mut rt);

    assert_eq!(text_of(&rt, "band-unreachable"), UNREACHABLE);
    assert_eq!(
        text_of(&rt, UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable"
    );
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), TRY_AGAIN);
    assert_eq!(
        rt.state.composer.text, "Keep going",
        "draft stays in composer"
    );
    let sent = asked(&mut replies);
    assert!(
        sent.is_empty(),
        "refused submit sends nothing to the Remote: {sent:?}"
    );

    // Pressing "Try again" sends RetryCatalogOrigin and turns the button into disabled "Trying…".
    press(&mut rt, UNREACHABLE_ACTION_KEY);
    settle(&mut rt);
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(req)) if req.origin() == &remote
        )),
        "Try again asks the runtime to retry {remote:?}: {asks:?}"
    );
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), TRYING);
    assert!(is_disabled(&rt, UNREACHABLE_ACTION_KEY));

    // A fresh Recovering attempt failing clears "Trying…" back to "Try again".
    mark_recovering(&mut rt, &remote, None, true);
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), TRY_AGAIN);
    assert!(!is_disabled(&rt, UNREACHABLE_ACTION_KEY));

    // ⌘R / Ctrl+R retries on every platform.
    let platform = rt.state.platform;
    let ev = KeyEvent {
        key: Key::Command('r'),
        mods: primary_mods(platform),
    };
    rt.key(ev);
    settle(&mut rt);
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(req)) if req.origin() == &remote
        )),
        "Cmd/Ctrl+R retries the Unreachable Remote: {asks:?}"
    );
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), TRYING);

    // When the Remote answers, what was shown of the loss leaves and nothing is said.
    mark_recovered(&mut rt, &remote);
    assert!(find(&rt, "band-unreachable").is_none());
    assert!(find(&rt, UNREACHABLE_LINE_KEY).is_none());
    assert!(
        rt.state.model.composer_line().is_none(),
        "nothing is said when the Remote answers"
    );
}

#[test]
fn grace_timer_deadline_reveals_line_after_one_second() {
    let (mut rt, _, _, remote, _) = open_remote_working_session();
    mark_recovering(&mut rt, &remote, None, false);
    assert!(find(&rt, UNREACHABLE_LINE_KEY).is_none());

    rt.update({
        let remote = remote.clone();
        move |w, _| {
            let _ = w.apply(ClientEvent::GraceElapsed(remote));
        }
    });
    settle(&mut rt);

    assert_eq!(text_of(&rt, "band-unreachable"), UNREACHABLE);
    assert_eq!(
        text_of(&rt, UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable"
    );
}

#[test]
fn three_actionable_reasons_wrap_in_full_in_tuis_sentences_and_non_actionable_brief_only() {
    let (mut rt, _, _, remote, _) = open_remote_working_session();

    let actionable = [
        UnreachableReason::RelayLoginNeeded {
            relay: "relay.example".to_owned(),
        },
        UnreachableReason::RelayCapReached {
            relay: "relay.example".to_owned(),
            limit: 4,
        },
        UnreachableReason::RelayDifferentAccounts {
            relay: "relay.example".to_owned(),
            account: Box::new(RelayAccount {
                username: "alice".to_owned(),
                provider: "github".to_owned(),
            }),
        },
    ];
    for reason in actionable {
        mark_recovering(&mut rt, &remote, Some(reason.clone()), true);
        let expected_full = unreachable_reason_actionable_in_full(&reason)
            .expect("actionable reason produces full sentence");
        assert_eq!(text_of(&rt, UNREACHABLE_DETAIL_KEY), expected_full);
        assert!(
            text_of(&rt, UNREACHABLE_LINE_TEXT_KEY).starts_with("studio is unreachable · "),
            "brief reason sits between studio is unreachable and the action"
        );
    }

    // Unknown/absent reason shows the plain summary with no wrapped full sentence beneath.
    mark_recovering(&mut rt, &remote, Some(UnreachableReason::Unknown), true);
    assert_eq!(
        text_of(&rt, UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable"
    );
    assert!(find(&rt, UNREACHABLE_DETAIL_KEY).is_none());
}

#[test]
fn composer_takes_draft_behind_disabled_send_and_refuses_pictures_and_working_turn_stills() {
    let (mut rt, _, _, remote, _) = open_remote_working_session();
    mark_recovering(&mut rt, &remote, None, true);

    // Working Turn reads "Working when studio last answered" with a static mark, no Stop, and Esc arms nothing.
    assert_eq!(
        text_of(&rt, "working-indicator-label"),
        "Working when studio last answered"
    );
    assert!(
        find(&rt, "working-indicator-stilled-mark").is_some(),
        "stilled indicator draws a static mark instead of a Spinner"
    );
    assert!(
        is_disabled(&rt, "composer-button"),
        "Send is disabled while Remote is Unreachable"
    );
    assert_eq!(
        text_of(&rt, "composer-button"),
        "Send",
        "Stop is not offered on a stilled working Turn"
    );

    // Pressing Esc arms no interrupt.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(
        !rt.state.model.interrupt_armed(),
        "Esc arms nothing while Remote is Unreachable"
    );

    // Composer still accepts a draft while disabled Send stays disabled; picture drop/paste returns veil's refusal.
    rt.update(|w, _| {
        w.composer.text = "Draft while unreachable".to_owned();
        w.composed();
        let refusal = w.refuse_picture_if_unreachable();
        assert_eq!(
            refusal.as_deref(),
            Some("studio is unreachable; pictures can't be attached until it answers")
        );
    });
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Draft while unreachable");
}

#[test]
fn pending_intervention_leaves_composer_place_and_retakes_it_when_remote_answers_keeping_draft() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());
    let session = fixtures::session();
    rt.update({
        let remote = remote.clone();
        let session = session.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            let now = w.session_clock.now();
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_moved(w, remote);
            fixtures::listing(
                w,
                vec![fixtures::listed_at(&session, "Approval session", now)],
            );
            let mut snapshot = fixtures::snapshot(&session, "Approval session");
            let (working, _) = fixtures::still_working(&mut snapshot);
            fixtures::pending_approval(
                &mut snapshot,
                working,
                ApprovalSubject::Network {
                    host_or_url: "https://api.example.test".to_owned(),
                },
                None,
                Some("Fetch metadata"),
            );
            fixtures::open(w, snapshot);
            w.present_intervention_if_unblocked();
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "pending Approval stands in composer's place before loss"
    );

    // Remote stops answering: Approval leaves, composer returns and takes a draft.
    mark_recovering(&mut rt, &remote, None, true);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_none(),
        "pending Approval leaves the composer's place while unreachable"
    );
    assert!(
        find(&rt, "composer").is_some(),
        "composer comes back in its place"
    );
    rt.update(|w, _| {
        w.composer.text = "Draft typed while approval was held".to_owned();
        w.composed();
    });
    settle(&mut rt);

    // Remote answers: Approval retakes the composer's place, and the draft stays kept in the model.
    mark_recovered(&mut rt, &remote);
    assert!(
        find(&rt, APPROVAL_PANEL_KEY).is_some(),
        "pending Approval retakes the composer's place on recovery"
    );
    let key = rt.state.model.draft_in_view();
    assert_eq!(
        rt.state.model.drafts().text(&key),
        "Draft typed while approval was held",
        "draft written while unreachable is kept"
    );
}

#[test]
fn queued_cards_subagent_stops_row_menu_settle_and_slash_commands_are_disabled_or_refused() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());
    let local = fixtures::session();
    let parent = fixtures::session();
    let child = fixtures::subagent_session(parent.id, "claude", Some("claude-sonnet-4-6"));
    let queued_id = PromptId::new();
    let parent_ref = SessionReference::new(remote.clone(), parent.id);
    let child_ref = SessionReference::new(remote.clone(), child.id);

    rt.update({
        let remote = remote.clone();
        let parent = parent.clone();
        let child = child.clone();
        let parent_ref = parent_ref.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            let now = w.session_clock.now();
            fixtures::listing_across(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
                vec![
                    (
                        Origin::Local,
                        vec![fixtures::listed_at(&local, "Local", now)],
                    ),
                    (
                        remote.clone(),
                        vec![fixtures::listed_at(&parent, "Parent session", now)],
                    ),
                ],
            );
            fixtures::landing_moved(w, remote.clone());
            let mut snapshot = fixtures::snapshot(&parent, "Parent session");
            fixtures::still_working(&mut snapshot);
            snapshot.prompts.push(Prompt {
                id: queued_id,
                text: "Run clippy next".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
                delivery: PromptDelivery::Queue,
                admission_order: PromptOrder(1),
                status: PromptStatus::Pending,
                withdrawal: None,
                author: None,
                taken: None,
                refused_in: None,
            });
            fixtures::open(w, snapshot);
            fixtures::subagent_tree(
                w,
                parent_ref,
                SubagentTreeSnapshot {
                    revision: shaman_protocol::SubagentTreeRevision::INITIAL,
                    top_level: fixtures::tree_top_level(
                        &parent,
                        "Parent session",
                        Some("claude"),
                        Some(ActivityStatus::Active),
                    ),
                    subagents: vec![fixtures::tree_entry(
                        child.id,
                        parent.id,
                        1,
                        "Investigator",
                        "Investigate failure",
                        ActivityStatus::Active,
                        Some("claude-sonnet-4-6"),
                    )],
                },
            );
            w.queue.hovered = Some(queued_id);
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    mark_recovering(&mut rt, &remote, None, true);

    // Queued card actions are disabled where they stand.
    assert!(is_disabled(&rt, &card_steer_key(queued_id)));
    assert!(is_disabled(&rt, &card_edit_key(queued_id)));
    assert!(is_disabled(&rt, &card_cancel_key(queued_id)));

    // Subagent entry Stop in the Aside secondary-press menu is disabled where it stands.
    let (sx, sy) = rt
        .find(&crate::aside::entry_key(&child_ref))
        .expect("Aside child entry");
    rt.secondary_down(sx, sy);
    rt.secondary_up(sx, sy);
    rt.frame(0.0);
    let aside_stop_enabled = rt
        .popup_menu()
        .expect("Aside secondary-press menu")
        .entries()
        .iter()
        .find_map(|entry| match entry {
            rune::PopupEntry::Item(item) if item.id() == crate::aside::STOP_SUBAGENT.0 => {
                Some(item.is_enabled())
            }
            _ => None,
        });
    assert_eq!(aside_stop_enabled, Some(false));
    rt.resolve_popup(None).unwrap();
    rt.frame(0.0);

    // Subagent Picker row Stop is disabled where it stands.
    rt.update(|w, _| {
        w.open_subagent_picker();
    });
    settle(&mut rt);
    assert!(find(&rt, SUBAGENT_PICKER_KEY).is_some());
    assert!(is_disabled(&rt, &picker_stop_key(&child_ref)));
    rt.update(|w, _| w.model.close_subagent_picker());
    settle(&mut rt);

    // Row menu mutating items (Settle, Rename, Choose icon, Delete) for a Remote's row are disabled where they stand.
    rt.update({
        let parent_ref = parent_ref.clone();
        move |w, _| {
            w.sidebar.menu = Some(crate::sessions::RowMenu {
                session: parent_ref,
                settled: false,
                unreadable: false,
                at: (100.0, 120.0),
            });
        }
    });
    settle(&mut rt);
    assert!(is_disabled(&rt, "row-menu-settle"));
    assert!(is_disabled(&rt, "row-menu-rename"));
    assert!(is_disabled(&rt, "row-menu-icon"));
    assert!(is_disabled(&rt, "row-menu-delete"));
    rt.update(|w, _| w.sidebar.menu = None);
    settle(&mut rt);

    // Slash command and Semantic Command reaching Origin are refused on the composer line.
    rt.update(|w, _| {
        w.composer.text = "/compact".to_owned();
        w.composed();
        w.submit(PromptDelivery::Queue);
    });
    settle(&mut rt);
    assert!(
        rt.state
            .model
            .composer_line()
            .is_some_and(|line| line.contains("studio")),
        "slash command refused on composer line"
    );
    assert_eq!(rt.state.composer.text, "/compact");

    rt.update(|w, tx| {
        assert!(w.run_command(SemanticCommandId::SessionSettle, tx));
    });
    settle(&mut rt);
    assert!(
        rt.state
            .model
            .composer_line()
            .is_some_and(|line| line.contains("studio"))
    );

    // Open the Subagent's own Session: the standing unreachable line appears above the Subagent bar, and Stop on
    // the Subagent bar is disabled where it stands.
    rt.update({
        let child = child.clone();
        move |w, _| {
            let mut snap = fixtures::snapshot(&child, "Investigate failure");
            fixtures::still_working(&mut snap);
            fixtures::open(w, snap);
        }
    });
    settle(&mut rt);
    assert!(
        find(&rt, UNREACHABLE_LINE_KEY).is_some(),
        "standing unreachable line appears on an open Subagent's Session"
    );
    assert_eq!(
        text_of(&rt, UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable"
    );
    assert!(is_disabled(&rt, SUBAGENT_BAR_STOP_KEY));
}

#[test]
fn open_workspace_dialog_stays_open_shows_reason_keeps_rows_disabled_and_carries_on() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());
    rt.update({
        let remote = remote.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_moved(w, remote.clone());
            fixtures::landing_in_repository(w);
            let request = w.model.open_workspace_picker(
                shaman_client_model::destination::DestinationPurpose::Landing(
                    shaman_client_model::landing::LandedBy::Choice,
                ),
            );
            let workspace = Workspace::directory(fixtures::workspace().join("api"));
            w.model.workspace_picker_mut().load(
                &request,
                WorkspaceListing {
                    revision: WorkspaceListingRevision {
                        run: Default::default(),
                        changes: 1,
                    },
                    workspaces: vec![workspace],
                    workspace_paths: WorkspacePaths::default(),
                },
            );
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    assert!(find(&rt, "workspace-picker-dialog").is_some());

    // Remote stops answering while Workspace Picker is open.
    mark_recovering(&mut rt, &remote, None, true);
    assert!(
        find(&rt, "workspace-picker-dialog").is_some(),
        "open dialog stays open"
    );
    assert_eq!(
        text_of(&rt, "workspace-picker-unreachable-text"),
        "studio is unreachable"
    );
    assert!(
        is_disabled(&rt, "workspace-picker-browse"),
        "choosing act is disabled while unreachable"
    );

    // Pressing Enter inside the dialog does not close it or send any request.
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(find(&rt, "workspace-picker-dialog").is_some());
    assert!(asked(&mut replies).is_empty());

    // Remote answers: dialog notice leaves and rows re-enable so the reader carries on.
    mark_recovered(&mut rt, &remote);
    assert!(find(&rt, "workspace-picker-dialog").is_some());
    assert!(find(&rt, "workspace-picker-unreachable").is_none());
    assert!(!is_disabled(&rt, "workspace-picker-browse"));
}

#[test]
fn open_worktree_dialog_stays_open_shows_reason_inside_grace_on_refused_act_and_carries_on() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());
    let root = fixtures::workspace();
    let linked_root = fixtures::workspace().join("work-feature");
    rt.update({
        let remote = remote.clone();
        let root = root.clone();
        let linked_root = linked_root.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_moved(w, remote.clone());
            let mut resolved = fixtures::in_a_repository(&root, &root, "main");
            resolved.checkouts.push(shaman_protocol::CheckoutSummary {
                association: fixtures::worktree(
                    linked_root.clone(),
                    shaman_protocol::CheckoutKind::Linked,
                ),
                revision: Some(shaman_protocol::CheckoutRevision::Branch {
                    name: "feature".to_owned(),
                    commit: None,
                }),
                availability: shaman_protocol::SourceControlAvailability::Available,
            });
            w.model.adopt_landing(resolved.clone());
            w.model.worktree_picker_mut().open(
                shaman_client_model::destination::DestinationPurpose::Landing(
                    shaman_client_model::landing::LandedBy::Choice,
                ),
            );
            w.model.worktree_picker_mut().load(resolved);
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    assert!(find(&rt, "worktree-picker-dialog").is_some());

    // Remote stops answering inside grace: banner stays quiet until a choosing act is refused.
    mark_recovering(&mut rt, &remote, None, false);
    assert!(find(&rt, "worktree-picker-dialog").is_some());
    assert!(find(&rt, "worktree-picker-unreachable").is_none());

    // Pressing Enter inside grace refuses the act, ends grace immediately, and keeps the dialog open.
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert!(find(&rt, "worktree-picker-dialog").is_some());
    assert_eq!(
        text_of(&rt, "worktree-picker-unreachable-text"),
        "studio is unreachable"
    );
    assert!(
        is_disabled(&rt, "worktree-picker-new"),
        "New worktree row is disabled while unreachable"
    );
    assert!(
        is_disabled(&rt, "worktree-picker-row-1"),
        "Worktree checkout rows are disabled while unreachable"
    );
    assert!(asked(&mut replies).is_empty());

    // Remote answers: dialog notice leaves and rows re-enable.
    mark_recovered(&mut rt, &remote);
    assert!(find(&rt, "worktree-picker-dialog").is_some());
    assert!(find(&rt, "worktree-picker-unreachable").is_none());
    assert!(!is_disabled(&rt, "worktree-picker-new"));
    assert!(!is_disabled(&rt, "worktree-picker-row-1"));
}

#[test]
fn open_directory_browser_disables_rows_blocks_navigation_and_preserves_provenance_on_recovery() {
    use shaman_client_model::destination::DestinationPurpose;
    use shaman_client_model::directory_browser::DirectoryBrowserProvenance;
    use shaman_protocol::{ChildDirectory, DirectoryListing, DirectorySourceControl};

    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());
    let root = fixtures::workspace();
    let child_path = root.join("packages");
    rt.update({
        let remote = remote.clone();
        let root = root.clone();
        let child_path = child_path.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_moved(w, remote.clone());
            fixtures::landing_in_repository(w);
            // Open Workspace Picker first, then step into Directory Browser with FromWorkspacePicker provenance.
            let ws_req = w.model.open_workspace_picker(DestinationPurpose::Landing(
                shaman_client_model::landing::LandedBy::Choice,
            ));
            w.model.workspace_picker_mut().load(
                &ws_req,
                WorkspaceListing {
                    revision: WorkspaceListingRevision {
                        run: Default::default(),
                        changes: 1,
                    },
                    workspaces: vec![Workspace::directory(root.clone())],
                    workspace_paths: WorkspacePaths::default(),
                },
            );
            w.model.workspace_picker_mut().step_aside();
            let ask = w.model.directory_browser_mut().open(
                remote.clone(),
                root.clone(),
                DirectoryBrowserProvenance::FromWorkspacePicker(DestinationPurpose::Landing(
                    shaman_client_model::landing::LandedBy::Choice,
                )),
            );
            w.model.directory_browser_mut().load(
                ask.listing_id,
                Ok(DirectoryListing {
                    root: root.clone(),
                    parent: root.parent().map(std::path::Path::to_path_buf),
                    source_control: DirectorySourceControl::Plain,
                    children: vec![ChildDirectory {
                        name: "packages".to_owned(),
                        path: child_path,
                        hidden: false,
                        source_control: DirectorySourceControl::Plain,
                    }],
                }),
            );
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    assert!(find(&rt, "directory-browser-dialog").is_some());
    assert!(!is_disabled(&rt, "directory-browser-row-0"));

    // Remote stops answering inside grace.
    mark_recovering(&mut rt, &remote, None, false);
    assert!(find(&rt, "directory-browser-unreachable").is_none());

    // Attempting to press or navigate a row inside grace is refused without mutating rows into Loading…,
    // and ends grace immediately so the inline banner appears.
    press(&mut rt, "directory-browser-row-0");
    rt.key(KeyEvent {
        key: Key::Right,
        mods: Mods::default(),
    });
    rt.key(KeyEvent {
        key: Key::Left,
        mods: Mods::default(),
    });
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "directory-browser-unreachable-text"),
        "studio is unreachable"
    );
    assert!(
        is_disabled(&rt, "directory-browser-row-0"),
        "Directory Browser rows are disabled while unreachable"
    );
    assert!(
        is_disabled(&rt, "directory-browser-choose"),
        "Directory Browser choose button is disabled while unreachable"
    );
    assert!(
        !rt.state.model.directory_browser().root_is_loading(),
        "refused navigation does not leave the browser stuck loading"
    );
    assert!(asked(&mut replies).is_empty());

    // Simulate a failed root listing while unreachable, then recover through RuntimeEvent::Catalog so
    // carry_on_pickers_after_recovery re-opens the browser preserving FromWorkspacePicker provenance.
    rt.update({
        let remote = remote.clone();
        let root = root.clone();
        move |w, _| {
            let ask = w.model.directory_browser_mut().open(
                remote.clone(),
                root,
                DirectoryBrowserProvenance::FromWorkspacePicker(DestinationPurpose::Landing(
                    shaman_client_model::landing::LandedBy::Choice,
                )),
            );
            let _ = w
                .model
                .directory_browser_mut()
                .load(ask.listing_id, Err("unreachable".to_owned()));
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    crate::testing::hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::Catalog {
            origin: remote.clone(),
            event: ManagedEvent::RemoteRecovered,
        },
    );
    settle(&mut rt);
    let recovery_asks = asked(&mut replies);
    assert!(
        recovery_asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ListDirectory { origin, .. }) if origin == &remote
        )),
        "recovery re-fetches Directory Browser listing: {recovery_asks:?}"
    );
    assert!(find(&rt, "directory-browser-unreachable").is_none());

    // Esc after recovery returns to Workspace Picker because FromWorkspacePicker provenance was preserved.
    rt.update(|w, tx| w.escape_directory_browser(tx));
    settle(&mut rt);
    assert!(find(&rt, "directory-browser-dialog").is_none());
    assert!(
        find(&rt, "workspace-picker-dialog").is_some(),
        "Esc returns to Workspace Picker when Directory Browser opened from it"
    );
}

#[test]
fn moving_the_landing_to_already_unreachable_remote_defers_resolution_until_recovery() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());

    rt.update({
        let remote = remote.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_in_repository(w);
            crate::testing::chose_on(w, remote.clone(), &fixtures::workspace());
            let _ = w.apply(ClientEvent::Catalog {
                origin: remote,
                event: Box::new(ManagedEvent::Recovering(RecoveryStatus {
                    attempt: 1,
                    retry_in: Duration::from_millis(50),
                    unreachable: None,
                })),
                moment: std::time::Instant::now(),
            });
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    // Moving the Landing to already-unreachable studio does not send a doomed ResolveWorkspace and leaves no raw
    // transport error in the composer line.
    rt.update({
        let remote = remote.clone();
        move |w, _| w.move_landing(remote)
    });
    settle(&mut rt);
    let turn_asks = asked(&mut replies);
    assert!(
        !turn_asks
            .iter()
            .any(|ask| matches!(ask, Ask::Runtime(RuntimeRequest::ResolveWorkspace { .. }))),
        "moving the landing to an already-unreachable Remote defers ResolveWorkspace: {turn_asks:?}"
    );
    assert!(
        rt.state.model.composer_line().is_none(),
        "no raw transport error stands beneath the unreachable line"
    );

    // When studio answers, the deferred Landing resolution is automatically sent.
    crate::testing::hand(
        &mut rt,
        shaman_client_runtime::RuntimeEvent::Catalog {
            origin: remote.clone(),
            event: ManagedEvent::RemoteRecovered,
        },
    );
    settle(&mut rt);
    let recovery_asks = asked(&mut replies);
    assert!(
        recovery_asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ResolveWorkspace { origin, .. }) if origin == &remote
        )),
        "recovery automatically resolves the deferred workspace of the landing: {recovery_asks:?}"
    );
}

#[test]
fn unheld_remote_session_reads_opens_when_it_answers_and_reattaches_on_recovery() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());
    let session = fixtures::session();
    let reference = SessionReference::new(remote.clone(), session.id);

    rt.update({
        let remote = remote.clone();
        let session = session.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            let now = w.session_clock.now();
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_moved(w, remote);
            fixtures::listing(
                w,
                vec![fixtures::listed_at(
                    &session,
                    "Remote architecture review",
                    now,
                )],
            );
        }
    });
    settle(&mut rt);
    mark_recovering(&mut rt, &remote, None, false);
    let _ = asked(&mut replies);

    // Open the unheld Session while its Remote is Unreachable.
    rt.update({
        let reference = reference.clone();
        move |w, _| w.open_session(reference)
    });
    settle(&mut rt);

    assert_eq!(text_of(&rt, "band-title"), "Remote architecture review");
    assert_eq!(text_of(&rt, "band-unreachable"), UNREACHABLE);
    assert_eq!(
        text_of(&rt, "opening-waiting-remote"),
        "studio is unreachable. This session opens when it answers."
    );
    assert!(
        !asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::Attach(_) | RuntimeRequest::ViewAndAttach(_))
        )),
        "opening an unheld Session on an Unreachable Remote waits instead of failing attach"
    );

    // When the Remote answers, the Client asks to attach the Session automatically.
    rt.update({
        let remote = remote.clone();
        move |w, _| {
            let applied = w.apply(ClientEvent::Catalog {
                origin: remote,
                event: Box::new(ManagedEvent::RemoteRecovered),
                moment: std::time::Instant::now(),
            });
            w.reply(shaman_client_runtime::owed::owed(applied));
        }
    });
    settle(&mut rt);

    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(target) | RuntimeRequest::Attach(target))
                if target == &reference
        )),
        "recovery automatically opens the waiting Session: {asks:?}"
    );
}

#[test]
fn provisional_session_caught_on_its_way_keeps_row_and_asks_again_once() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());

    rt.update({
        let remote = remote.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_moved(w, remote);
            fixtures::landing_in_repository(w);
            w.composer.text = "Run the remote suite".to_owned();
            w.composed();
            w.submit(PromptDelivery::Queue);
        }
    });
    settle(&mut rt);
    let first_asks = asked(&mut replies);
    assert!(
        first_asks
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. }))),
        "initial submit sends CreateSession: {first_asks:?}"
    );

    // Remote stops answering before the Session began.
    mark_recovering(&mut rt, &remote, None, true);
    assert_eq!(
        text_of(&rt, "provisional-error"),
        "studio stopped answering before this session began."
    );
    assert!(
        is_disabled(&rt, "provisional-retry"),
        "Try again is disabled while Remote is Unreachable"
    );

    // Remote answers: Client asks again by itself, once.
    rt.update({
        let remote = remote.clone();
        move |w, _| {
            let applied = w.apply(ClientEvent::Catalog {
                origin: remote,
                event: Box::new(ManagedEvent::RemoteRecovered),
                moment: std::time::Instant::now(),
            });
            w.reply(shaman_client_runtime::owed::owed(applied));
        }
    });
    settle(&mut rt);
    let retry_asks = asked(&mut replies);
    assert_eq!(
        retry_asks
            .iter()
            .filter(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. })))
            .count(),
        1,
        "recovery automatically asks CreateSession again once: {retry_asks:?}"
    );

    // If it drops a second time, it does NOT auto-retry a second time.
    mark_recovering(&mut rt, &remote, None, true);
    rt.update({
        let remote = remote.clone();
        move |w, _| {
            let applied = w.apply(ClientEvent::Catalog {
                origin: remote,
                event: Box::new(ManagedEvent::RemoteRecovered),
                moment: std::time::Instant::now(),
            });
            w.reply(shaman_client_runtime::owed::owed(applied));
        }
    });
    settle(&mut rt);
    let second_asks = asked(&mut replies);
    assert!(
        !second_asks
            .iter()
            .any(|ask| matches!(ask, Ask::Model(ClientTransition::CreateSession { .. }))),
        "auto-retry happens at most once: {second_asks:?}"
    );
}

#[test]
fn revoked_access_targets_the_same_machine_from_the_banner_and_sidebar() {
    for menu in [false, true] {
        let (mut rt, _, _replies, remote, _) = open_remote_working_session();
        mark_recovering(&mut rt, &remote, None, true);
        rt.update(move |w, _| {
            w.land_remote_connectivity_checked(
                "studio".into(),
                Ok(shaman_protocol::RemoteHealth {
                    protocol_version: None,
                    status: RemoteStatus::Revoked,
                    unreachable: None,
                    host: None,
                    wrong_pin: false,
                }),
            );
            if menu {
                w.sidebar.unreachable_menu = Some(crate::sessions::UnreachableRowMenu {
                    origin: remote,
                    at: (100., 120.),
                });
            }
        });
        settle(&mut rt);
        assert_eq!(
            text_of(&rt, UNREACHABLE_DETAIL_KEY),
            "Use a fresh invite from studio."
        );
        assert_eq!(
            text_of(&rt, "unreachable-studio-login-needed"),
            "Pairing ended"
        );
        let (key, role) = if menu {
            ("unreachable-menu-pair-again", "menuitem")
        } else {
            (UNREACHABLE_ACTION_KEY, "button")
        };
        let control = find(&rt, key).unwrap();
        assert_eq!(control.role, role);
        assert_eq!(control.label.as_deref(), Some("Pair again"));
        rt.use_clipboard(&rune::clipboard::memory());
        press(&mut rt, key);
        settle(&mut rt);
        assert!(find(&rt, "invite-retry").is_some());
        rt.paste(crate::invite::example());
        settle(&mut rt);
        assert!(rt.state.model.has_retarget_warning());
    }
}

#[test]
fn relay_login_needed_opens_local_settings_on_line_and_sidebar_row_second_line() {
    let (mut rt, recorded, _, remote, _) = open_remote_working_session();
    use shaman_client_model::relays::LOGIN_TO_RECONNECT;
    let listing = fixtures::lapsed_relay(&rt.state, None);
    crate::testing::land(
        &mut rt,
        crate::testing::server(ManagedEvent::Relays(listing)),
    );
    let relay = "https://relay.example";
    mark_recovering(
        &mut rt,
        &remote,
        Some(UnreachableReason::RelayLoginNeeded {
            relay: relay.to_owned(),
        }),
        true,
    );

    // Standing line offers "Log in to reconnect" and wraps the full login-needed sentence.
    assert_eq!(
        text_of(&rt, UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable · login needed at https://relay.example"
    );
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), LOGIN_TO_RECONNECT);
    assert!(
        text_of(&rt, UNREACHABLE_DETAIL_KEY)
            .contains("Login needed at the relay at https://relay.example")
    );

    // Sidebar's `[unreachable]` row gains a second line "login needed" with "Log in to reconnect".
    assert_eq!(
        text_of(&rt, "unreachable-studio-login-needed"),
        LOGIN_NEEDED
    );
    assert_eq!(text_of(&rt, "unreachable-studio-login"), LOGIN_TO_RECONNECT);

    press(&mut rt, UNREACHABLE_ACTION_KEY);
    settle(&mut rt);
    assert!(rt.state.settings.is_open());
    assert!(recorded.copied.borrow().is_empty());
    rt.update(|w, tx| w.close_settings(tx));
    settle(&mut rt);

    // The Sidebar row's context menu also offers "Log in to reconnect".
    rt.update({
        let remote = remote.clone();
        move |w, _| {
            w.sidebar.unreachable_menu = Some(crate::sessions::UnreachableRowMenu {
                origin: remote,
                at: (100.0, 120.0),
            });
        }
    });
    settle(&mut rt);
    assert_eq!(text_of(&rt, "unreachable-menu-login"), LOGIN_TO_RECONNECT);
    press(&mut rt, "unreachable-menu-login");
    settle(&mut rt);
    assert!(rt.state.settings.is_open());
    assert!(recorded.copied.borrow().is_empty());
}

#[test]
fn settlement_retries_only_the_blocked_origin_once_and_keeps_the_selected_draft() {
    use crate::testing::{land, server};
    let (mut rt, _, mut replies, origin, _) = open_remote_working_session();
    let mut listing = fixtures::lapsed_relay(&rt.state, None);
    land(&mut rt, server(ManagedEvent::Relays(listing.clone())));
    mark_recovering(
        &mut rt,
        &origin,
        Some(UnreachableReason::RelayLoginNeeded {
            relay: listing.relays[0].address.clone(),
        }),
        true,
    );
    rt.update(|w, _| {
        w.composer.text = "unsent draft".into();
        w.composed();
        w.composer.set_selection(7, 12);
    });
    settle(&mut rt);
    let _ = asked(&mut replies);
    listing.relays[0].state = shaman_protocol::RelayState::LoggedIn;
    for revision in [2, 3] {
        listing.revision = revision;
        land(&mut rt, server(ManagedEvent::Relays(listing.clone())));
    }
    settle(&mut rt);
    let asks = asked(&mut replies);
    assert_eq!(asks.iter().filter(|a| matches!(a,Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(r)) if r.origin()==&origin)).count(),1);
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), TRY_AGAIN);
    mark_recovered(&mut rt, &origin);
    assert!(find(&rt, UNREACHABLE_LINE_KEY).is_none());
    assert_eq!(rt.state.composer.text, "unsent draft");
    assert_eq!(rt.state.composer.selected(), "draft");
}

#[test]
fn mixed_failures_lead_to_login_then_review_the_identity_and_keep_details_open() {
    use crate::testing::{land, server};
    let (mut rt, _, mut replies, origin, _) = open_remote_working_session();
    let listing = fixtures::lapsed_relay(&rt.state, None);
    let reason = UnreachableReason::RelayLoginNeeded {
        relay: listing.relays[0].address.clone(),
    };
    land(&mut rt, server(ManagedEvent::Relays(listing)));
    mark_recovering(&mut rt, &origin, Some(reason), true);
    rt.update(|w, _| {
        w.land_remote_connectivity_checked(
            "studio".into(),
            Ok(shaman_protocol::RemoteHealth {
                status: RemoteStatus::Unavailable,
                wrong_pin: true,
                protocol_version: None,
                host: None,
                unreachable: None,
            }),
        )
    });
    settle(&mut rt);
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), "Log in to reconnect");
    mark_recovering(&mut rt, &origin, None, true);
    assert!(text_of(&rt, UNREACHABLE_LINE_TEXT_KEY).contains("Wrong server identity"));
    assert_eq!(
        text_of(&rt, UNREACHABLE_ACTION_KEY),
        "Review connection details"
    );
    press(&mut rt, UNREACHABLE_ACTION_KEY);
    settle(&mut rt);
    let key = crate::settings::serving::remote_part_key("studio", "details");
    assert!(find(&rt, &key).is_some());
    rt.update(|w, tx| w.show_recovery_details("studio", tx));
    settle(&mut rt);
    assert!(find(&rt, &key).is_some());
    assert!(!asked(&mut replies).iter().any(|a| matches!(
        a,
        Ask::Own(crate::run::OwnRequest::CheckRemoteConnectivity { .. })
            | Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(_))
    )));
}

#[test]
fn account_mismatch_offers_review_on_the_sidebar_and_retry_opens_the_existing_account() {
    use crate::testing::{land, server};
    let (mut rt, _, mut replies, origin, _) = open_remote_working_session();
    let mut listing = fixtures::lapsed_relay(&rt.state, None);
    let account = RelayAccount {
        username: "alex".into(),
        provider: "github".into(),
    };
    listing.relays[0].account = Some(account.clone());
    listing.relays[0].state = shaman_protocol::RelayState::LoggedIn;
    let reason = UnreachableReason::RelayDifferentAccounts {
        relay: listing.relays[0].address.clone(),
        account: Box::new(account),
    };
    land(&mut rt, server(ManagedEvent::Relays(listing)));
    mark_recovering(&mut rt, &origin, Some(reason), true);
    assert_eq!(text_of(&rt, "unreachable-studio-login"), "Review relay");
    assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), "Review relay");
    rt.update(|w, tx| {
        w.run_command(SemanticCommandId::RemoteRetry, tx);
    });
    settle(&mut rt);
    assert!(rt.state.settings.is_open());
    assert!(find(&rt, "relay-login-https://relay.example").is_some());
    assert!(!asked(&mut replies).iter().any(|a| matches!(
        a,
        Ask::Runtime(RuntimeRequest::RelayEntries(_) | RuntimeRequest::RetryCatalogOrigin(_))
    )));
}

#[test]
fn desktop_and_terminal_claim_the_same_lapse_and_only_the_winner_displays_it() {
    use crate::run::{OwnAnswer, OwnRequest};
    use crate::testing::{hand_own, land, server};
    use shaman::tui::{Application, ApplicationEvent};
    let (mut rt, _, mut replies, _, _) = open_remote_working_session();
    let mut app = Application::default();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    for (revision, desktop_wins) in [(1, true), (2, false)] {
        let lapse = uuid::Uuid::from_u128(revision.into());
        let mut listing = fixtures::lapsed_relay(&rt.state, Some(lapse));
        listing.revision = revision;
        let address = listing.relays[0].address.clone();
        app.handle_event(ApplicationEvent::Managed(
            shaman::managed_client::ManagedEvent::Relays(listing.clone()),
        ))
        .unwrap();
        assert!(app.take_relay_notice_claims().is_empty());
        terminal.draw(|f| app.render(f)).unwrap();
        assert_eq!(
            app.take_relay_notice_claims(),
            vec![(address.clone(), lapse)]
        );
        land(&mut rt, server(ManagedEvent::Relays(listing)));
        settle(&mut rt);
        assert!(asked(&mut replies).iter().any(
            |a| matches!(a,Ask::Own(OwnRequest::ClaimLogin(a,id)) if a==&address && *id==lapse)
        ));
        hand_own(
            &mut rt,
            OwnAnswer::LoginClaim(address.clone(), lapse, desktop_wins),
        );
        app.handle_event(ApplicationEvent::RelayLoginNeededNoticeClaimed {
            address,
            lapse,
            claimed: !desktop_wins,
        })
        .unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert_eq!(screen.contains("Login needed at"), !desktop_wins);
        assert_eq!(find(&rt, "notice-strip-text").is_some(), desktop_wins);
    }
}

#[test]
fn direct_work_stays_connected_while_one_claimed_lapse_offers_login() {
    use crate::run::{OwnAnswer, OwnRequest};
    use crate::testing::{hand_own, land, server};
    use shaman_protocol::RelayState;
    let (mut rt, _, mut replies, _, _) = open_remote_working_session();
    let address = "https://relay.example";
    let lapse = uuid::Uuid::from_u128(42);
    let mut listing = fixtures::lapsed_relay(&rt.state, Some(lapse));
    land(&mut rt, server(ManagedEvent::Relays(listing.clone())));
    settle(&mut rt);
    assert_eq!(
        asked(&mut replies)
            .iter()
            .filter(|a| matches!(a,Ask::Own(OwnRequest::ClaimLogin(_,id)) if *id==lapse))
            .count(),
        1
    );
    hand_own(&mut rt, OwnAnswer::LoginClaim(address.into(), lapse, true));
    settle(&mut rt);
    assert!(text_of(&rt, "notice-strip-text").contains("Login needed"));
    assert!(find(&rt, UNREACHABLE_LINE_KEY).is_none());
    listing.revision += 1;
    listing.relays[0].login_needed_notice = None;
    listing.relays[0].state = RelayState::LoggedIn;
    land(&mut rt, server(ManagedEvent::Relays(listing)));
    settle(&mut rt);
    assert!(find(&rt, "notice-strip-text").is_none());
    assert!(
        !asked(&mut replies)
            .iter()
            .any(|a| matches!(a, Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(_))))
    );
}

#[test]
fn login_notice_scene_survives_synchronising_the_strip() {
    let mut rt = Opening::new().open().rt;
    crate::testing::pose(&mut rt, "notice-strip-relay");
    rt.update(|w, _| w.sync_notices());
    settle(&mut rt);
    assert!(text_of(&rt, "notice-strip-text").contains("Login needed at https://relay.example"));
    assert!(find(&rt, UNREACHABLE_LINE_KEY).is_none());
}

#[test]
fn unreachable_debug_scenes_render_without_error() {
    for name in [
        "unreachable-open",
        "unreachable-login-needed",
        "unreachable-different-accounts",
        "unreachable-wrong-identity",
        "unreachable-waiting-open",
        "unreachable-provisional",
        "unreachable-landing",
        "unreachable-dialog",
    ] {
        let mut rt = Opening::new().open().rt;
        crate::testing::pose(&mut rt, name);
        settle(&mut rt);
        assert!(
            find(&rt, "window").is_some(),
            "scene {name} rendered window root"
        );
    }
}

#[test]
fn landing_toward_unreachable_remote_shows_band_refuses_readings_and_keeps_draft() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    let remote = Origin::Remote("studio".to_owned());

    rt.update({
        let remote = remote.clone();
        move |w, _| {
            w.server = crate::whole_window::ServerStanding::Attached;
            fixtures::remotes(
                w,
                vec![fixtures::remote("studio", "aa", RemoteStatus::Available)],
            );
            fixtures::landing_moved(w, remote);
            fixtures::landing_in_repository(w);
        }
    });
    settle(&mut rt);
    mark_recovering(&mut rt, &remote, None, true);
    let _ = asked(&mut replies);

    assert_eq!(text_of(&rt, "band-unreachable"), UNREACHABLE);
    assert_eq!(
        text_of(&rt, UNREACHABLE_LINE_TEXT_KEY),
        "studio is unreachable"
    );

    // Pressing the Workspace reading opens no picker and says why on the composer line.
    press(&mut rt, "reading-workspace");
    settle(&mut rt);
    assert!(
        find(&rt, "workspace-picker-dialog").is_none(),
        "Workspace reading opens no picker while Remote is Unreachable"
    );
    assert!(
        rt.state
            .model
            .composer_line()
            .is_some_and(|line| line.contains("studio")),
        "composer line says why the reading could not open a picker"
    );

    // Sending a Prompt is refused and kept.
    rt.update(|w, _| {
        w.composer.text = "Start work on studio".to_owned();
        w.composed();
        w.submit(PromptDelivery::Queue);
    });
    settle(&mut rt);
    assert_eq!(rt.state.composer.text, "Start work on studio");
    assert!(rt.state.model.provisional().is_none());
    assert!(asked(&mut replies).is_empty());
}
