//! Headless tests for Move session (Move Picker, refusals, Sidekick refusal, Move under way, Stop giving up a waiting
//! Move, band Workspace & Checkout State update), Context Breakdown dialog (read once, breakdown rows, 5 items +
//! "N more", Reserved/Free/Unoccupied, Unsupported beside Context Fill), and Compact context (issue #885, spec E17).

use std::path::PathBuf;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::context::ContextBreakdownRefusal;
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::{ManagedEvent, SessionEvent};
use shaman_client_model::moves::MOVE_PENDING_SAID;
use shaman_client_model::sidebar::SidebarListingScope;
use shaman_client_model::transcript::UnitKey;
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, AgentSelection, CheckoutKind, CheckoutRevision,
    CheckoutSummary, ChildDirectory, ContextBreakdown, ContextFill, ContextItem, ContextPart,
    ContextSource, DirectoryListing, DirectorySourceControl, ExecutionDirectory,
    ExecutionDirectoryStatus, ModelId, MoveDestination, MoveLocation, MoveOutcome, Origin,
    PendingMove, ProviderId, ResolvedWorkspace, SessionId, SessionListItem, SessionTimestamp,
    SourceControlAvailability, SourceControlCapability, TranscriptItem, Workspace,
    WorkspaceListing, WorkspaceListingRevision, WorkspacePaths, WorkspaceUnavailability,
};

use crate::fixtures;
use crate::palette::{palette_row_key, palette_row_reason_key};
use crate::platform::Platform;
use crate::run::Desktop;
use crate::testing::{Opening, asked, element, find, hand, pose, press, running, text_of};
use crate::window::Window;

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    settle(rt);
}

fn send_text(rt: &mut Runtime<Window>, text: &str) {
    rt.update(|w, _| {
        w.composer.focused = true;
        w.composer.insert(text);
        w.composed();
    });
    settle(rt);
}

fn running_posed(name: &str, platform: Platform) -> (Runtime<Window>, Replies<Desktop>) {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    pose(&mut rt, name);
    rt.update(move |w, _| w.platform = platform);
    settle(&mut rt);
    let _ = asked(&mut replies);
    (rt, replies)
}

fn is_disabled(rt: &Runtime<Window>, key: &str) -> bool {
    rt.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(key))
        .is_some_and(|(_, node)| node.is_disabled())
}

fn root_dir(name: &str) -> PathBuf {
    fixtures::workspace()
        .parent()
        .unwrap_or(&fixtures::workspace())
        .join(name)
}

fn listing_of(workspaces: Vec<Workspace>) -> WorkspaceListing {
    WorkspaceListing {
        revision: WorkspaceListingRevision {
            run: Default::default(),
            changes: 1,
        },
        workspace_paths: WorkspacePaths::default(),
        workspaces,
    }
}

fn resolved_repo_with_worktrees() -> (ResolvedWorkspace, PathBuf, PathBuf) {
    let main_root = fixtures::workspace();
    let linked_root = root_dir("work-linked");
    let mut resolved = fixtures::in_a_repository(&main_root, &main_root, "main");
    if let Some(repo) = resolved.workspace.repository.as_deref_mut() {
        repo.capabilities.create_checkout = SourceControlCapability::Available;
    }
    let linked_assoc = fixtures::worktree(linked_root.clone(), CheckoutKind::Linked);
    resolved.checkouts.push(CheckoutSummary {
        association: linked_assoc,
        revision: Some(CheckoutRevision::Branch {
            name: "feature/move".to_owned(),
            commit: Some("1234567890abcdef".to_owned()),
        }),
        availability: SourceControlAvailability::Available,
    });
    (resolved, main_root, linked_root)
}

#[test]
fn move_picker_opens_swaps_to_workspace_and_directory_browser_and_esc_steps_back_one_at_a_time() {
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    let session = rt
        .state
        .model
        .open()
        .reference()
        .expect("open session")
        .clone();

    // Open Move Picker through the "Move session" command.
    let mut ran = false;
    rt.update(|w, tx| ran = w.run_command(SemanticCommandId::SessionMove, tx));
    settle(&mut rt);
    assert!(ran);
    assert!(rt.state.model.worktree_picker().open);
    assert_eq!(text_of(&rt, "worktree-picker-title"), "Move session");
    let dialog = element(&rt, "worktree-picker-dialog");
    assert_eq!(dialog.role, "dialog");
    assert_eq!(dialog.label.as_deref(), Some("Move session"));

    let req_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::MovePicker,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("Move Picker asks ResolveWorkspace(MovePicker)");

    let (resolved, main_root, _linked_root) = resolved_repo_with_worktrees();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            outlook: Origin::Local,
            surface: WorkspaceResolutionSurface::MovePicker,
            request_id: req_id,
            result: Ok(resolved),
        },
    );
    settle(&mut rt);

    // Worktree rows plus "Another workspace…" and "Browse…".
    assert!(find(&rt, "worktree-picker-new").is_some());
    assert!(find(&rt, "worktree-picker-row-1").is_some());
    assert!(find(&rt, "worktree-picker-row-2").is_some());
    assert_eq!(
        text_of(&rt, "worktree-picker-another-workspace-label"),
        "Another workspace…"
    );
    assert_eq!(text_of(&rt, "worktree-picker-browse-label"), "Browse…");

    // Pressing "Another workspace…" swaps dialog contents to the Workspace Picker.
    press(&mut rt, "worktree-picker-another-workspace");
    settle(&mut rt);
    assert!(rt.state.model.workspace_picker().is_open());
    assert!(!rt.state.model.worktree_picker().open);
    assert!(find(&rt, "workspace-picker-dialog").is_some());
    assert_eq!(text_of(&rt, "workspace-picker-title"), "Move session");

    let list_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
            _ => None,
        })
        .expect("Another workspace… lists workspaces");

    let other_path = root_dir("other-repo");
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request: list_req,
            listing: listing_of(vec![Workspace::directory(other_path)]),
        },
    );
    settle(&mut rt);

    // Pressing "Browse directories…" inside Workspace Picker swaps to the Directory Browser.
    press(&mut rt, "workspace-picker-browse");
    settle(&mut rt);
    assert!(rt.state.model.directory_browser().is_open());
    assert!(!rt.state.model.workspace_picker().is_open());
    assert!(find(&rt, "directory-browser-dialog").is_some());
    assert_eq!(text_of(&rt, "directory-browser-title"), "Move session");
    let browse_ask = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory { listing_id, .. }) => Some(listing_id),
            _ => None,
        })
        .expect("Browse lists directory");
    hand(
        &mut rt,
        RuntimeEvent::DirectoryListed {
            listing_id: browse_ask,
            result: Ok(DirectoryListing {
                root: main_root.clone(),
                parent: main_root.parent().map(PathBuf::from),
                children: vec![ChildDirectory {
                    name: "sub".to_owned(),
                    path: main_root.join("sub"),
                    hidden: false,
                    source_control: DirectorySourceControl::Plain,
                }],
                source_control: DirectorySourceControl::Plain,
            }),
        },
    );
    settle(&mut rt);
    assert!(
        element(&rt, "directory-browser-choose")
            .label
            .as_deref()
            .is_some_and(|label| label.starts_with("Move to ")),
        "Directory Browser choose button reads Move to … while moving"
    );

    // Esc steps back one picker at a time: Directory Browser -> Workspace Picker -> Move Picker -> composer.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(
        !rt.state.model.directory_browser().is_open()
            && rt.state.model.workspace_picker().is_open(),
        "1st Esc returns from Directory Browser to Workspace Picker"
    );
    send_key(&mut rt, Key::Escape, BARE);
    assert!(
        !rt.state.model.workspace_picker().is_open() && rt.state.model.worktree_picker().open,
        "2nd Esc returns from Workspace Picker to Move Picker"
    );

    // Pressing "Browse…" directly from Move Picker swaps to Directory Browser, and Esc returns to Move Picker.
    press(&mut rt, "worktree-picker-browse");
    settle(&mut rt);
    let _ = asked(&mut replies);
    assert!(rt.state.model.directory_browser().is_open());
    send_key(&mut rt, Key::Escape, BARE);
    assert!(
        !rt.state.model.directory_browser().is_open() && rt.state.model.worktree_picker().open,
        "Esc from Move Picker's Browse… returns to Move Picker"
    );

    // Final Esc closes Move Picker and returns focus to the composer.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.worktree_picker().open);
    assert!(rt.state.composer.focused);

    // Bare `/move` also opens the Move Picker for the open Session and clears the draft.
    send_text(&mut rt, "/move");
    send_key(&mut rt, Key::Enter, BARE);
    assert!(rt.state.composer.text.is_empty());
    assert!(rt.state.model.worktree_picker().open);
    assert_eq!(
        rt.state.model.worktree_picker().purpose(),
        Some(&shaman_client_model::destination::DestinationPurpose::Move { session })
    );
}

#[test]
fn move_bare_repository_asks_which_worktree_and_esc_withdraws_question() {
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    let bare_root = root_dir("bare-repo.git");
    let wt_root = root_dir("bare-main");

    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::SessionMove, tx);
    });
    settle(&mut rt);
    let move_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::MovePicker,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("MovePicker resolve");
    let (resolved, _, _) = resolved_repo_with_worktrees();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            outlook: Origin::Local,
            surface: WorkspaceResolutionSurface::MovePicker,
            request_id: move_req,
            result: Ok(resolved),
        },
    );
    settle(&mut rt);

    // Swap to Workspace Picker and choose a bare workspace.
    press(&mut rt, "worktree-picker-another-workspace");
    settle(&mut rt);
    let list_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
            _ => None,
        })
        .expect("ListWorkspaces");
    let mut bare_resolved = fixtures::in_a_repository(&bare_root, &wt_root, "main");
    bare_resolved.execution_status = ExecutionDirectoryStatus::RequiresWorkingCopy;
    bare_resolved.execution_directory = None;
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request: list_req,
            listing: listing_of(vec![bare_resolved.workspace.clone()]),
        },
    );
    settle(&mut rt);

    // Select the bare workspace row (row 0 is Browse directories…, row 1 is bare_ws).
    press(&mut rt, "workspace-picker-row-1");
    settle(&mut rt);
    let ws_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::MoveWorkspace,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("MoveWorkspace resolve");

    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            outlook: Origin::Local,
            surface: WorkspaceResolutionSurface::MoveWorkspace,
            request_id: ws_req,
            result: Ok(bare_resolved),
        },
    );
    settle(&mut rt);

    // Worktree question stands over Workspace Picker.
    assert!(rt.state.model.worktree_picker().open);
    assert!(rt.state.model.worktree_picker().asks_which());
    assert!(text_of(&rt, "worktree-picker-current").starts_with("Which worktree of "));

    // Esc withdraws the question back to Workspace Picker, then Esc returns to Move Picker.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.model.worktree_picker().open);
    assert!(rt.state.model.workspace_picker().is_open());
    send_key(&mut rt, Key::Escape, BARE);
    assert!(rt.state.model.worktree_picker().open);
    assert!(!rt.state.model.worktree_picker().asks_which());
}

#[test]
fn move_refusals_appear_in_the_picker_that_asked_and_sidekick_session_cannot_be_moved() {
    // 1. Refusal inside Move Picker (unavailable worktree).
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::SessionMove, tx);
    });
    settle(&mut rt);
    let req_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::MovePicker,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("MovePicker resolve");
    let (mut resolved, _, _) = resolved_repo_with_worktrees();
    resolved.checkouts[1].availability = SourceControlAvailability::Unavailable {
        reason: "Worktree directory is missing on disk".to_owned(),
    };
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            outlook: Origin::Local,
            surface: WorkspaceResolutionSurface::MovePicker,
            request_id: req_id,
            result: Ok(resolved),
        },
    );
    settle(&mut rt);
    let _ = asked(&mut replies);

    press(&mut rt, "worktree-picker-row-2");
    settle(&mut rt);
    assert!(rt.state.model.worktree_picker().open);
    assert_eq!(
        text_of(&rt, "worktree-picker-error"),
        "Worktree directory is missing on disk"
    );
    assert!(asked(&mut replies).is_empty(), "refused move sends nothing");

    // 2. Refusal inside Workspace Picker (unavailable workspace).
    press(&mut rt, "worktree-picker-another-workspace");
    settle(&mut rt);
    let list_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
            _ => None,
        })
        .expect("ListWorkspaces");
    let mut missing = Workspace::directory(root_dir("gone-workspace"));
    missing.unavailable = Some(WorkspaceUnavailability::Gone);
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request: list_req,
            listing: listing_of(vec![missing]),
        },
    );
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "workspace-picker-row-2-name"),
        "gone-workspace"
    );
    press(&mut rt, "workspace-picker-row-2");
    settle(&mut rt);
    assert!(rt.state.model.workspace_picker().is_open());
    assert!(
        find(&rt, "workspace-picker-refusal").is_some(),
        "Workspace Picker shows refusal inside itself"
    );
    assert!(asked(&mut replies).is_empty());

    // 2b. Refusal inside Directory Browser (bare repository resolution fails).
    press(&mut rt, "workspace-picker-browse");
    settle(&mut rt);
    let listing_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory { listing_id, .. }) => Some(listing_id),
            _ => None,
        })
        .expect("ListDirectory");
    let browse_root = fixtures::workspace();
    let bare_child = browse_root.join("bare-repo");
    hand(
        &mut rt,
        RuntimeEvent::DirectoryListed {
            listing_id,
            result: Ok(DirectoryListing {
                root: browse_root.clone(),
                parent: browse_root.parent().map(PathBuf::from),
                children: vec![ChildDirectory {
                    name: "bare-repo".to_owned(),
                    path: bare_child.clone(),
                    hidden: false,
                    source_control: DirectorySourceControl::BareRepository,
                }],
                source_control: DirectorySourceControl::Plain,
            }),
        },
    );
    settle(&mut rt);
    assert_eq!(text_of(&rt, "directory-browser-row-1-name"), "bare-repo");
    press(&mut rt, "directory-browser-row-1");
    settle(&mut rt);
    press(&mut rt, "directory-browser-choose");
    settle(&mut rt);
    let resolve_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::MoveWorkspace,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("MoveWorkspace resolve from Directory Browser");
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            outlook: Origin::Local,
            surface: WorkspaceResolutionSurface::MoveWorkspace,
            request_id: resolve_id,
            result: Err("Cannot inspect bare repository".to_owned()),
        },
    );
    settle(&mut rt);
    assert!(rt.state.model.directory_browser().is_open());
    assert_eq!(
        text_of(&rt, "directory-browser-refusal"),
        "Cannot inspect bare repository"
    );

    // 3. A Sidekick's Session cannot be moved: dimmed in palette & menu, refused on `/move`.
    let (mut sk_rt, mut sk_replies) = running_posed("mac", Platform::Mac);
    let sidekick_ws = fixtures::workspace();
    hand(
        &mut sk_rt,
        RuntimeEvent::Lifecycle(ManagedEvent::WorkspaceListing(WorkspaceListing {
            revision: WorkspaceListingRevision {
                run: Default::default(),
                changes: 1,
            },
            workspace_paths: WorkspacePaths {
                sidekick_workspace: Some(sidekick_ws.to_string_lossy().into_owned()),
                ..WorkspacePaths::default()
            },
            workspaces: Vec::new(),
        })),
    );
    settle(&mut sk_rt);
    let _ = asked(&mut sk_replies);

    // Palette dims "Move session" with the Sidekick refusal sentence.
    sk_rt.update(|w, _| {
        let _ = w.open_palette();
    });
    settle(&mut sk_rt);
    let expected_reason =
        "A sidekick's session never moves: the sidekick workspace is what makes it one";
    assert_eq!(
        text_of(
            &sk_rt,
            &palette_row_reason_key(SemanticCommandId::SessionMove)
        ),
        expected_reason
    );
    assert!(is_disabled(
        &sk_rt,
        &palette_row_key(SemanticCommandId::SessionMove)
    ));
    sk_rt.update(|w, tx| w.dismiss_palette(tx));
    settle(&mut sk_rt);

    // `/move` is refused on the composer line and does not open the Move Picker.
    send_text(&mut sk_rt, "/move");
    send_key(&mut sk_rt, Key::Enter, BARE);
    assert!(!sk_rt.state.model.worktree_picker().open);
    assert_eq!(text_of(&sk_rt, "composer-line"), expected_reason);
    assert!(asked(&mut sk_replies).is_empty());
}

#[test]
fn move_under_way_readings_composer_line_answers_failure_stop_and_band_update() {
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    let session = rt
        .state
        .model
        .open()
        .reference()
        .expect("open session")
        .clone();
    let old_workspace = rt
        .state
        .model
        .open()
        .snapshot()
        .expect("snapshot")
        .session
        .workspace
        .clone();
    // Narrow Sidebar to the old workspace so we can verify follow_move updates it too.
    rt.update(|w, _| {
        w.model
            .sidebar_mut()
            .choose_scope(SidebarListingScope::Workspace {
                origin: shaman_protocol::Origin::Local,
                workspace: old_workspace.clone(),
            });
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    // Open Move Picker and choose the linked worktree.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::SessionMove, tx);
    });
    settle(&mut rt);
    let req_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::MovePicker,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("MovePicker resolve");
    let (resolved, main_root, linked_root) = resolved_repo_with_worktrees();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            outlook: Origin::Local,
            surface: WorkspaceResolutionSurface::MovePicker,
            request_id: req_id,
            result: Ok(resolved),
        },
    );
    settle(&mut rt);

    press(&mut rt, "worktree-picker-row-2");
    settle(&mut rt);
    assert!(!rt.state.model.worktree_picker().open);
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Model(ClientTransition::MoveSession { session: s, request })
            if *s == session
                && matches!(&request.destination, MoveDestination::Directory { path } if *path == linked_root)
    )));

    // While the Move ask is in flight, Working Indicator says "Moving session".
    assert_eq!(text_of(&rt, "working-indicator-label"), "Moving session");

    // Server answers Pending: Working Indicator says "Waiting to move", composer line holds the pending sentence,
    // Transcript holds the active Move row, and composer button is Stop.
    let move_id = ActivityId::new();
    let mut pending_snap = rt.state.model.open().snapshot().expect("snapshot").clone();
    pending_snap.session.status = shaman_protocol::SessionStatus::Idle;
    pending_snap.session.working_since = None;
    for turn in &mut pending_snap.turns {
        turn.status = shaman_protocol::TurnStatus::Completed;
    }
    pending_snap.activities.push(Activity::Move {
        id: move_id,
        status: ActivityStatus::Active,
        from: MoveLocation {
            execution_directory: ExecutionDirectory {
                path: main_root.clone(),
            },
            branch: Some("main".to_owned()),
        },
        to: MoveLocation {
            execution_directory: ExecutionDirectory {
                path: linked_root.clone(),
            },
            branch: Some("feature/move".to_owned()),
        },
        to_checkout: None,
        error: None,
        new_worktree: false,
        settled_at: None,
    });
    pending_snap.transcript.push(TranscriptItem::Activity {
        activity_id: move_id,
    });
    pending_snap.session.pending_move = Some(PendingMove {
        activity_id: move_id,
        destination: ExecutionDirectory {
            path: linked_root.clone(),
        },
        checkout: None,
    });
    let pending_summary = match fixtures::listed_at(
        &pending_snap.session,
        &pending_snap.title,
        SessionTimestamp(10_000),
    ) {
        SessionListItem::Readable(summary) => *summary,
        SessionListItem::Unreadable(_) => unreachable!(),
    };
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(pending_snap))),
    );
    hand(
        &mut rt,
        RuntimeEvent::SessionMoved {
            session: session.clone(),
            outcome: Box::new(MoveOutcome::Pending {
                session: pending_summary.clone(),
                not_run: Vec::new(),
            }),
        },
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, "working-indicator-label"), "Waiting to move");
    assert_eq!(
        text_of(&rt, "composer-line"),
        format!("{MOVE_PENDING_SAID}{}", linked_root.display())
    );
    let move_text_key = crate::transcript::text_key(&UnitKey::Activity(move_id).to_string());
    assert!(
        text_of(&rt, &move_text_key).contains("Moving from ")
            && text_of(&rt, &move_text_key).contains("once the session settles"),
        "Transcript holds the active Move row: {}",
        text_of(&rt, &move_text_key)
    );
    assert_eq!(
        element(&rt, "composer-button").label.as_deref(),
        Some("Stop")
    );

    // Pressing the composer's Stop button gives up the waiting Move via InterruptSession.
    let _ = asked(&mut replies);
    press(&mut rt, "composer-button");
    settle(&mut rt);
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Model(ClientTransition::InterruptSession { session: s }) if *s == session
        )),
        "composer's Stop gives up a waiting Move via InterruptSession"
    );

    // Other Move answers and a failure read on the composer line.
    hand(
        &mut rt,
        RuntimeEvent::SessionMoved {
            session: session.clone(),
            outcome: Box::new(MoveOutcome::AlreadyThere {
                session: pending_summary.clone(),
            }),
        },
    );
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "The session already works there."
    );

    hand(
        &mut rt,
        RuntimeEvent::SessionMoved {
            session: session.clone(),
            outcome: Box::new(MoveOutcome::PendingCancelled {
                session: pending_summary,
            }),
        },
    );
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "The pending move is cancelled, and the session stays where it works."
    );

    hand(
        &mut rt,
        RuntimeEvent::SessionMoveFailed {
            session: session.clone(),
            error: "Destination directory is not accessible".to_owned(),
        },
    );
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Destination directory is not accessible"
    );

    // When the Move applies: Transcript holds the completed Move row, band Workspace & Checkout State change,
    // and Sidebar narrowed to the old Workspace follows to the new one.
    let new_checkout = fixtures::worktree(linked_root.clone(), CheckoutKind::Linked);
    let new_workspace = Workspace::directory(linked_root.clone());
    let mut applied_snap = rt.state.model.open().snapshot().expect("snapshot").clone();
    applied_snap.session.pending_move = None;
    applied_snap.session.workspace = new_workspace.clone();
    applied_snap.session.execution_directory = ExecutionDirectory {
        path: linked_root.clone(),
    };
    applied_snap.session.checkout = Some(new_checkout.clone());
    for activity in &mut applied_snap.activities {
        if let Activity::Move { id, status, .. } = activity
            && *id == move_id
        {
            *status = ActivityStatus::Completed;
        }
    }
    rt.update(|w, _| {
        fixtures::reads_branch(w, &Origin::Local, &new_checkout, "feature/move");
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(applied_snap))),
    );
    settle(&mut rt);

    assert!(
        text_of(&rt, &move_text_key).starts_with("Moved from "),
        "Transcript holds the completed Move row: {}",
        text_of(&rt, &move_text_key)
    );
    assert_eq!(text_of(&rt, "band-workspace"), "work-linked");
    assert_eq!(
        text_of(&rt, "band-checkout-state"),
        "feature/move (worktree)"
    );
    assert_eq!(
        *rt.state.model.sidebar().scope(),
        SidebarListingScope::Workspace {
            origin: shaman_protocol::Origin::Local,
            workspace: new_workspace,
        }
    );
}

#[test]
fn context_breakdown_opens_reads_once_shows_rows_and_unsupported_fallback() {
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    let session = rt
        .state
        .model
        .open()
        .reference()
        .expect("open session")
        .clone();

    // Open Context Breakdown via "Show context".
    let mut ran = false;
    rt.update(|w, tx| ran = w.run_command(SemanticCommandId::SessionContext, tx));
    settle(&mut rt);
    assert!(ran);
    assert!(rt.state.dialogs.context.is_open());
    assert!(find(&rt, "context-dialog").is_some());
    let dialog = element(&rt, "context-dialog");
    assert_eq!(dialog.role, "dialog");
    assert_eq!(dialog.label.as_deref(), Some("Context"));
    assert!(find(&rt, "context-dialog-reading").is_some());

    let asks = asked(&mut replies);
    let request_ids: Vec<uuid::Uuid> = asks
        .iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadContextBreakdown {
                session: s,
                request_id,
            }) if *s == session => Some(*request_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        request_ids.len(),
        1,
        "Show context asks ReadContextBreakdown once as it opens"
    );
    let request_id = request_ids[0];

    // Deliver breakdown with 7 items under Instructions, plus Reserved and Free.
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 54_200,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 3_400,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Instructions,
                        tokens: 14_800,
                        items: vec![
                            ContextItem {
                                label: "item-1.md".to_owned(),
                                tokens: 1_000,
                            },
                            ContextItem {
                                label: "item-2.md".to_owned(),
                                tokens: 5_000,
                            },
                            ContextItem {
                                label: "item-3.md".to_owned(),
                                tokens: 3_000,
                            },
                            ContextItem {
                                label: "item-4.md".to_owned(),
                                tokens: 2_000,
                            },
                            ContextItem {
                                label: "item-5.md".to_owned(),
                                tokens: 1_500,
                            },
                            ContextItem {
                                label: "item-6.md".to_owned(),
                                tokens: 1_300,
                            },
                            ContextItem {
                                label: "item-7.md".to_owned(),
                                tokens: 1_000,
                            },
                        ],
                    },
                ],
                reserved_tokens: Some(33_000),
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    assert_eq!(
        text_of(&rt, "context-dialog-fill"),
        "54.2K of 200K tokens (27%)"
    );
    assert_eq!(text_of(&rt, "context-dialog-part-0-label"), "System prompt");
    assert_eq!(text_of(&rt, "context-dialog-part-0-tokens"), "3.4K");
    assert_eq!(text_of(&rt, "context-dialog-part-0-share"), "2%");
    assert_eq!(text_of(&rt, "context-dialog-part-1-label"), "Instructions");
    assert_eq!(text_of(&rt, "context-dialog-part-1-tokens"), "14.8K");
    assert_eq!(text_of(&rt, "context-dialog-part-1-share"), "7%");

    // Top 5 items sorted descending, then "2 more".
    assert_eq!(text_of(&rt, "context-dialog-item-0-label"), "item-2.md");
    assert_eq!(text_of(&rt, "context-dialog-item-4-label"), "item-6.md");
    assert_eq!(text_of(&rt, "context-dialog-item-5-label"), "2 more");
    assert_eq!(text_of(&rt, "context-dialog-item-5-tokens"), "2K");
    assert!(find(&rt, "context-dialog-item-6").is_none());

    // Reserved and Free.
    assert_eq!(
        text_of(&rt, "context-dialog-capacity-reserved-label"),
        "Reserved"
    );
    assert_eq!(
        text_of(&rt, "context-dialog-capacity-reserved-tokens"),
        "33K"
    );
    assert_eq!(
        text_of(&rt, "context-dialog-capacity-reserved-share"),
        "17%"
    );
    assert_eq!(text_of(&rt, "context-dialog-capacity-free-label"), "Free");
    assert_eq!(text_of(&rt, "context-dialog-capacity-free-tokens"), "113K");
    assert_eq!(text_of(&rt, "context-dialog-capacity-free-share"), "56%");

    // Session updates and ticks while the dialog stands open do NOT re-read context.
    let updated_snap = rt.state.model.open().snapshot().expect("snapshot").clone();
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(updated_snap))),
    );
    hand(&mut rt, RuntimeEvent::Tick);
    settle(&mut rt);
    assert!(
        asked(&mut replies).iter().all(|ask| !matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ReadContextBreakdown { .. })
        )),
        "Context Breakdown is read once as it opens and not again"
    );

    // Esc closes the dialog and restores focus to the composer.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.dialogs.context.is_open());
    assert!(rt.state.composer.focused);

    // Unsupported provider: TUI's exact sentence stands beside the Session's Context Fill.
    let mut codex_snap = rt.state.model.open().snapshot().expect("snapshot").clone();
    codex_snap.session.agent_selection = Some(AgentSelection {
        provider: ProviderId::new("codex"),
        model: ModelId::new("gpt-5.4"),
        options: Vec::new(),
    });
    codex_snap.session.context_fill = Some(ContextFill {
        occupied_tokens: 42_500,
        capacity_tokens: Some(128_000),
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(codex_snap))),
    );
    settle(&mut rt);
    let _ = asked(&mut replies);

    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::SessionContext, tx);
    });
    settle(&mut rt);
    let req2 = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadContextBreakdown { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .expect("second ReadContextBreakdown");
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req2,
            result: Err(ContextBreakdownRefusal::Unsupported),
        },
    );
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "context-dialog-fill"),
        "42.5K of 128K tokens (33%)"
    );
    assert_eq!(
        text_of(&rt, "context-dialog-unsupported"),
        "Codex does not say what fills its context."
    );
    send_key(&mut rt, Key::Escape, BARE);

    // Unavailable breakdown: shows persisted Context Fill beside muted reason.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::SessionContext, tx);
    });
    settle(&mut rt);
    let req3 = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadContextBreakdown { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .expect("third ReadContextBreakdown");
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req3,
            result: Err(ContextBreakdownRefusal::Unavailable(
                "This session's provider is not running".to_owned(),
            )),
        },
    );
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "context-dialog-fill"),
        "42.5K of 128K tokens (33%)"
    );
    assert_eq!(
        text_of(&rt, "context-dialog-unavailable"),
        "This session's provider is not running"
    );
    assert!(find(&rt, "context-dialog-error").is_none());
    send_key(&mut rt, Key::Escape, BARE);

    // Recorded breakdown: displays the recorded caption right beneath the fill.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::SessionContext, tx);
    });
    settle(&mut rt);
    let req4 = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadContextBreakdown { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .expect("fourth ReadContextBreakdown");
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req4,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 42_500,
                    capacity_tokens: Some(128_000),
                },
                parts: vec![ContextPart {
                    source: ContextSource::Messages,
                    tokens: 42_500,
                    items: Vec::new(),
                }],
                reserved_tokens: None,
                recorded: true,
            }),
        },
    );
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "context-dialog-note"),
        "Last measured · provider not running"
    );
}

#[test]
fn compact_context_from_command_acts_at_once_without_instructions_while_slash_takes_them() {
    let (mut rt, mut replies) = running_posed("mac", Platform::Mac);
    let session = rt
        .state
        .model
        .open()
        .reference()
        .expect("open session")
        .clone();

    // 1. From Command Palette: acts at once with no instructions.
    rt.update(|w, _| {
        let _ = w.open_palette();
    });
    settle(&mut rt);
    rt.update(|w, tx| w.activate_palette_command(SemanticCommandId::SessionCompact, tx));
    settle(&mut rt);
    assert!(!rt.state.model.command_palette().is_open());
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Model(ClientTransition::CompactSession { session: s, request })
                if *s == session && request.instructions.is_none()
        )),
        "Compact context from palette acts at once with no instructions"
    );

    // 2. `/compact <instructions>` still takes instructions.
    send_text(&mut rt, "/compact keep decisions about the move picker");
    send_key(&mut rt, Key::Enter, BARE);
    assert!(rt.state.composer.text.is_empty());
    assert!(
        asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Model(ClientTransition::CompactSession { session: s, request })
                if *s == session
                    && request.instructions.as_deref()
                        == Some("keep decisions about the move picker")
        )),
        "/compact <instructions> forwards instructions"
    );

    // 3. In a Subagent's Session: Compact context is dimmed and refused.
    let mut sub_snap = rt.state.model.open().snapshot().expect("snapshot").clone();
    sub_snap.session.parent = Some(SessionId::new());
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(sub_snap))),
    );
    settle(&mut rt);
    let _ = asked(&mut replies);

    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::SessionCompact, tx);
    });
    settle(&mut rt);
    assert_eq!(
        text_of(&rt, "composer-line"),
        "A subagent's context is compacted only when its provider chooses to"
    );
    assert!(asked(&mut replies).is_empty());
}

#[test]
fn move_and_context_scenes_render_expected_surfaces() {
    let mut rt = Opening::new().open().rt;

    pose(&mut rt, "move-picker");
    assert_eq!(text_of(&rt, "worktree-picker-title"), "Move session");
    assert_eq!(
        text_of(&rt, "worktree-picker-another-workspace-label"),
        "Another workspace…"
    );
    assert_eq!(text_of(&rt, "worktree-picker-browse-label"), "Browse…");

    pose(&mut rt, "move-waiting");
    assert_eq!(text_of(&rt, "working-indicator-label"), "Waiting to move");
    assert!(text_of(&rt, "composer-line").starts_with(MOVE_PENDING_SAID));
    assert_eq!(
        element(&rt, "composer-button").label.as_deref(),
        Some("Stop")
    );

    pose(&mut rt, "move-applied");
    assert_eq!(text_of(&rt, "band-workspace"), "work-feature");
    assert_eq!(
        text_of(&rt, "band-checkout-state"),
        "feature/move (worktree)"
    );

    pose(&mut rt, "context-breakdown");
    assert_eq!(
        text_of(&rt, "context-dialog-fill"),
        "54.2K of 200K tokens (27%)"
    );
    assert_eq!(text_of(&rt, "context-dialog-item-5-label"), "2 more");
    assert_eq!(
        text_of(&rt, "context-dialog-capacity-reserved-label"),
        "Reserved"
    );
    assert_eq!(text_of(&rt, "context-dialog-capacity-free-label"), "Free");

    pose(&mut rt, "context-unsupported");
    assert_eq!(
        text_of(&rt, "context-dialog-fill"),
        "42.5K of 128K tokens (33%)"
    );
    assert_eq!(
        text_of(&rt, "context-dialog-unsupported"),
        "Codex does not say what fills its context."
    );
}
