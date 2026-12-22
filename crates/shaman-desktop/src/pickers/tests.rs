//! Headless tests covering the Workspace Picker, Worktree Selector (and linked-Worktree removal confirmation),
//! Directory Browser, every state of a place on the Landing, Remote dialog headers & requests, and keyboard focus
//! returning to the composer.

use std::path::PathBuf;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::workspaces::WorkspaceResolutionSurface;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AgentSelection, CheckoutBranchOutcome, CheckoutKind, CheckoutRemovalInspection,
    CheckoutRemovalPreview, CheckoutRemovalTarget, CheckoutRevision, CheckoutSummary,
    ChildDirectory, DirectoryListing, DirectorySourceControl, ExecutionDirectoryStatus, Health,
    LandingChoice, LandingMachine, LandingWorkspace, LifecycleState, Origin, PathStyle, ProviderId,
    RemoveCheckoutResult, Repository, RepositoryId, RepositoryLocation, ResolvedWorkspace,
    ServerIdentity, SourceControlAvailability, SourceControlCapabilities, SourceControlCapability,
    Workspace, WorkspaceListing, WorkspaceListingRevision, WorkspacePaths, WorkspaceUnavailability,
};

use super::{DIALOG_WIDTH, directory, workspace, worktree};
use crate::fixtures;
use crate::platform::Platform;
use crate::testing::{
    Opened, asked, element, find, hand, opened, pose, press, rect, running, said_by, text_of,
};
use crate::window::Window;

type Replies = shaman_client_runtime::Replies<crate::run::Desktop>;

fn settled(rt: &mut Runtime<Window>) {
    for _ in 0..8 {
        rt.frame(0.25);
    }
}

fn focused(rt: &Runtime<Window>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn primary(platform: Platform) -> Mods {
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

fn send_key(rt: &mut Runtime<Window>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

fn send_text(rt: &mut Runtime<Window>, text: &str) {
    rt.key(KeyEvent {
        key: Key::Text(text.to_owned()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn double_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to press keyed {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn home_dir() -> PathBuf {
    fixtures::workspace()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(fixtures::workspace)
}

fn workspace_paths() -> WorkspacePaths {
    WorkspacePaths {
        home: Some(home_dir().to_string_lossy().into_owned()),
        sidekick_workspace: Some(
            home_dir()
                .join(".shaman")
                .join("sidekick")
                .to_string_lossy()
                .into_owned(),
        ),
        ..WorkspacePaths::default()
    }
}

/// Announces `health` on the Local lifecycle stream with `provider` as the Server's new-session agent (or no agent
/// when `None`).
fn announce_server_agent(rt: &mut Runtime<Window>, provider: Option<&str>) {
    let health = Health::new(
        ServerIdentity {
            instance_id: uuid::Uuid::nil(),
            pid: 1,
            protocol_version: shaman_protocol::PROTOCOL_VERSION,
            build_identity: "shaman-build-v1:test".to_owned(),
        },
        LifecycleState::Ready,
    )
    .with_onboarded(true)
    .with_workspace_paths(workspace_paths())
    .with_new_session_agent_selection(provider.map(|name| AgentSelection {
        provider: ProviderId::new(name),
        model: shaman_protocol::ModelId::new("default"),
        options: Default::default(),
    }));
    hand(
        rt,
        RuntimeEvent::Lifecycle(shaman_managed_client::ManagedEvent::Connected(health)),
    );
}

fn landed_in(resolved: ResolvedWorkspace) -> (Runtime<Window>, Replies) {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    crate::testing::opens_in(&mut rt, resolved);
    asked(&mut replies);
    settled(&mut rt);
    (rt, replies)
}

fn on_repository_landing() -> (Runtime<Window>, Replies) {
    let root = fixtures::workspace();
    landed_in(fixtures::in_a_repository(&root, &root, "main"))
}

fn bare_resolved() -> ResolvedWorkspace {
    let root = home_dir().join("bare.git");
    let repository = Repository {
        id: RepositoryId("bare-repo".to_owned()),
        system: "git".to_owned(),
        metadata_directory: root.clone(),
        location: RepositoryLocation::Bare { root: root.clone() },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities {
            create_checkout: SourceControlCapability::Available,
            remove_checkout: SourceControlCapability::Available,
            ..SourceControlCapabilities::discovery_only()
        },
        origin_url: None,
    };
    let mut ws = Workspace::directory(root);
    ws.repository = Some(Box::new(repository));
    ws.source_control = SourceControlAvailability::Available;
    ResolvedWorkspace {
        execution_status: ExecutionDirectoryStatus::RequiresWorkingCopy,
        workspace: ws,
        execution_directory: None,
        checkout: None,
        checkouts: Vec::new(),
    }
}

fn sample_workspace_listing(current: Workspace) -> WorkspaceListing {
    let mut current = current;
    current.description = Some(shaman_protocol::WorkspaceDescription {
        text: "Main desktop repository".to_owned(),
        set: true,
    });
    let mut alpha = Workspace::directory(home_dir().join("alpha"));
    alpha.description = Some(shaman_protocol::WorkspaceDescription {
        text: "Alpha service".to_owned(),
        set: true,
    });
    let bare = bare_resolved().workspace;
    let mut missing = Workspace::directory(home_dir().join("gone-repo"));
    missing.unavailable = Some(WorkspaceUnavailability::Gone);
    WorkspaceListing {
        revision: WorkspaceListingRevision {
            run: Default::default(),
            changes: 1,
        },
        workspace_paths: workspace_paths(),
        workspaces: vec![alpha, current, bare, missing],
    }
}

fn sample_repository_with_linked() -> (ResolvedWorkspace, PathBuf) {
    let root = fixtures::workspace();
    let linked_root = home_dir().join("work-feature");
    let mut resolved = fixtures::in_a_repository(&root, &root, "main");
    if let Some(repo) = resolved.workspace.repository.as_deref_mut() {
        repo.capabilities.create_checkout = SourceControlCapability::Available;
        repo.capabilities.remove_checkout = SourceControlCapability::Available;
    }
    let linked_assoc = fixtures::worktree(linked_root.clone(), CheckoutKind::Linked);
    resolved.checkouts.push(CheckoutSummary {
        association: linked_assoc,
        revision: Some(CheckoutRevision::Branch {
            name: "feature/pickers".to_owned(),
            commit: Some("abcdef0123456789".to_owned()),
        }),
        availability: SourceControlAvailability::Available,
    });
    (resolved, linked_root)
}

// ---- Workspace Picker ----

#[test]
fn workspace_picker_opens_via_chord_shows_rows_marks_description_and_refuses_unavailable() {
    for platform in Platform::ALL {
        let (mut rt, mut replies) = on_repository_landing();
        rt.update(move |w, _| w.platform = platform);
        rt.frame(0.0);

        // Open via ⌘O / Ctrl+O.
        send_key(&mut rt, Key::Command('o'), primary(platform));
        assert_eq!(text_of(&rt, "workspace-picker-title"), workspace::TITLE);
        assert_eq!(rect(&rt, "workspace-picker-dialog").w, DIALOG_WIDTH);
        assert_eq!(
            focused(&rt).as_deref(),
            Some("workspace-picker-search"),
            "{platform:?}: search field holds keys"
        );
        assert!(find(&rt, "workspace-picker-loading").is_some());

        let request = asked(&mut replies)
            .into_iter()
            .find_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
                _ => None,
            })
            .expect("opening Workspace Picker lists Workspaces");
        let current = rt.state.model.landing().workspace().clone();
        hand(
            &mut rt,
            RuntimeEvent::WorkspacesListed {
                request,
                listing: sample_workspace_listing(current),
            },
        );

        // Browse row stands first while no query is typed.
        assert!(find(&rt, "workspace-picker-browse").is_some());
        // Current Workspace stands first among Workspaces, with its presented root (`~/work` / `~\work`) and current mark.
        assert_eq!(text_of(&rt, "workspace-picker-row-1-name"), "work");
        let expected_root = if cfg!(windows) { r"~\work" } else { "~/work" };
        assert_eq!(text_of(&rt, "workspace-picker-row-1-root"), expected_root);
        assert!(find(&rt, "workspace-picker-row-1-current").is_some());
        // Bare and unavailable Workspaces are marked.
        let bare_present =
            (0..6).any(|i| find(&rt, &format!("workspace-picker-row-{i}-bare")).is_some());
        let unavailable_index = (0..6)
            .find(|i| find(&rt, &format!("workspace-picker-row-{i}-unavailable")).is_some())
            .expect("unavailable Workspace is marked");
        assert!(bare_present, "bare Workspace is marked");

        // The picker opens focused on the current Workspace, showing its Description and the way to edit it.
        assert_eq!(
            text_of(&rt, "workspace-picker-description"),
            "Main desktop repository"
        );
        let expected_edit_hint = match platform {
            Platform::Mac => "⌘E",
            Platform::Windows | Platform::Linux => "Ctrl+E",
        };
        assert_eq!(
            text_of(&rt, "workspace-picker-edit-description"),
            format!("{}\n{expected_edit_hint}", workspace::EDIT_DESCRIPTION)
        );
        // Stepping down moves onto `alpha` and updates the Description beneath the rows.
        send_key(&mut rt, Key::Down, Mods::default());
        assert_eq!(
            text_of(&rt, "workspace-picker-description"),
            "Alpha service"
        );

        // Typing a query hides the Browse row and narrows the rows.
        send_text(&mut rt, "gone");
        assert!(
            find(&rt, "workspace-picker-browse").is_none(),
            "Browse row disappears once a query is typed"
        );
        // Choosing an unavailable Workspace opens nothing and says why inside the picker.
        send_key(&mut rt, Key::Enter, Mods::default());
        assert!(
            find(&rt, "workspace-picker-dialog").is_some(),
            "picker stays open on refusal"
        );
        assert!(
            find(&rt, "workspace-picker-refusal").is_some(),
            "picker explains why unavailable Workspace could not open (row {unavailable_index})"
        );
        assert!(asked(&mut replies).is_empty(), "nothing asked of Server");

        // Escape closes the picker and returns keys to the composer.
        send_key(&mut rt, Key::Escape, Mods::default());
        assert!(find(&rt, "workspace-picker-dialog").is_none());
        assert_eq!(
            focused(&rt).as_deref(),
            Some("composer"),
            "{platform:?}: closing dialog returns keys to composer"
        );
    }
}

#[test]
fn workspace_picker_description_editor_saves_handles_failure_and_cancels() {
    let (mut rt, mut replies) = on_repository_landing();
    let platform = rt.state.platform;
    press(&mut rt, "reading-workspace");
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
            _ => None,
        })
        .unwrap();
    let current = rt.state.model.landing().workspace().clone();
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request,
            listing: sample_workspace_listing(current.clone()),
        },
    );
    // The picker opens focused on the current Workspace; open the Description editor via ⌘E / Ctrl+E.
    send_key(&mut rt, Key::Command('e'), primary(platform));
    assert!(find(&rt, "workspace-description-input").is_some());
    assert_eq!(focused(&rt).as_deref(), Some("workspace-description-input"));

    // Type extra text and press Return to save.
    send_text(&mut rt, " updated");
    send_key(&mut rt, Key::Enter, Mods::default());
    let saved_ask = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::SetWorkspaceDescription {
                origin,
                workspace_id,
                description,
                ..
            }) => Some((origin, workspace_id, description)),
            _ => None,
        })
        .expect("Return submits SetWorkspaceDescription");
    assert_eq!(saved_ask.0, Origin::Local);
    assert_eq!(saved_ask.1, current.id);
    assert_eq!(saved_ask.2, "Main desktop repository updated");

    // Pressing Esc while a save is in flight must NOT dismiss the editor.
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(
        find(&rt, "workspace-description-input").is_some(),
        "Esc does not cancel an in-flight Description save"
    );
    assert!(
        rt.state
            .model
            .workspace_picker()
            .description_editor()
            .is_some_and(|editor| editor.saving)
    );

    // Server refusal keeps editor open, re-syncs/focuses the field, and shows the error.
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceDescriptionSetFailed {
            origin: Origin::Local,
            workspace_id: current.id.clone(),
            error: "disk full".to_owned(),
        },
    );
    assert_eq!(text_of(&rt, "workspace-description-status"), "disk full");
    assert_eq!(
        rt.state.pickers.description_edit.text,
        "Main desktop repository updated"
    );
    assert_eq!(focused(&rt).as_deref(), Some("workspace-description-input"));

    // Saving again and succeeding returns to the Workspace Picker search field.
    send_key(&mut rt, Key::Enter, Mods::default());
    let _ = asked(&mut replies);
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceDescriptionSaved {
            origin: Origin::Local,
            workspace_id: current.id,
        },
    );
    assert!(find(&rt, "workspace-description-input").is_none());
    assert!(find(&rt, "workspace-picker-search").is_some());
    assert_eq!(focused(&rt).as_deref(), Some("workspace-picker-search"));

    // Escape from Description editor cancels back to Workspace Picker.
    press(&mut rt, "workspace-picker-edit-description");
    assert!(find(&rt, "workspace-description-input").is_some());
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(find(&rt, "workspace-description-input").is_none());
    assert!(find(&rt, "workspace-picker-search").is_some());
}

#[test]
fn workspace_picker_list_keys_honor_mac_ctrl_n_p_only_on_mac() {
    // On Mac, Ctrl+N / Ctrl+P step the list.
    let (mut rt, mut replies) = on_repository_landing();
    rt.update(|w, _| w.platform = Platform::Mac);
    rt.frame(0.0);
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorkspaceList, tx);
    });
    rt.frame(0.0);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
            _ => None,
        })
        .unwrap();
    let current = rt.state.model.landing().workspace().clone();
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request,
            listing: sample_workspace_listing(current.clone()),
        },
    );
    // Picker opens focused on current Workspace; Ctrl+P steps up to Browse, Ctrl+N steps back down.
    assert_eq!(
        rt.state
            .model
            .workspace_picker()
            .selected_target()
            .map(|(_, id)| id),
        Some(current.id.clone()),
    );
    send_key(
        &mut rt,
        Key::Command('p'),
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
    assert!(
        rt.state.model.workspace_picker().browse_is_selected(),
        "Mac Ctrl+P steps up to Browse"
    );
    send_key(
        &mut rt,
        Key::Command('n'),
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
    assert_eq!(
        rt.state
            .model
            .workspace_picker()
            .selected_target()
            .map(|(_, id)| id),
        Some(current.id.clone()),
        "Mac Ctrl+N steps down back to current Workspace"
    );

    // On Windows, Ctrl+P / Ctrl+N do NOT step the list.
    rt.update(|w, _| w.platform = Platform::Windows);
    rt.frame(0.0);
    send_key(
        &mut rt,
        Key::Command('p'),
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
    assert_eq!(
        rt.state
            .model
            .workspace_picker()
            .selected_target()
            .map(|(_, id)| id),
        Some(current.id),
        "Windows Ctrl+P does not step the list"
    );
}

// ---- Choosing a Workspace: Resolving beside Spinner, Send waits, refusal restores Landing ----

#[test]
fn choosing_a_workspace_shows_it_beside_spinner_keeps_send_waiting_and_recovers_on_refusal() {
    let (mut rt, mut replies) = on_repository_landing();
    press(&mut rt, "reading-workspace");
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
            _ => None,
        })
        .unwrap();
    let current = rt.state.model.landing().workspace().clone();
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request,
            listing: sample_workspace_listing(current),
        },
    );
    // Select `alpha` (row index 2: 0=Browse, 1=current work, 2=alpha).
    press(&mut rt, "workspace-picker-row-2");
    assert!(find(&rt, "workspace-picker-dialog").is_none());
    assert_eq!(focused(&rt).as_deref(), Some("composer"));

    // Landing names `alpha` beside a Spinner while resolving.
    assert!(
        said_by(&rt, "reading-workspace-text")
            .unwrap()
            .ends_with("alpha")
    );
    assert!(find(&rt, "reading-resolving").is_some());
    assert!(find(&rt, "reading-checkout").is_none());

    let resolve_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::WorkspacePicker,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("choosing a Workspace asks to resolve it");

    // Composer still accepts a draft, and Send waits (refuses with waiting message, keeps draft).
    send_text(&mut rt, "Start here");
    send_key(&mut rt, Key::Enter, Mods::default());
    assert!(
        text_of(&rt, "composer-line").contains("alpha"),
        "Send waits while resolving: {}",
        text_of(&rt, "composer-line")
    );
    assert_eq!(rt.state.composer.text, "Start here");

    // Refusal restores the previous Landing and says why on the composer line.
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::WorkspacePicker,
            request_id: resolve_id,
            result: Err("permission denied".to_owned()),
        },
    );
    assert!(find(&rt, "reading-resolving").is_none());
    assert_eq!(
        said_by(&rt, "reading-checkout-text").as_deref(),
        Some("main")
    );
    assert!(text_of(&rt, "composer-line").contains("permission denied"));
}

/// A reader who chooses a Workspace before the window has been told where it opens has gone somewhere of their own
/// choosing: that ask is kept only until the choice is read, its answer meanwhile shows nothing, and no later run asks
/// where the window opens.
#[test]
fn a_workspace_chosen_before_the_window_knows_where_it_opens_is_where_it_stands() {
    let Opened { mut rt, .. } = opened();
    let mut replies = running(&mut rt);
    let opening_id = rt
        .state
        .resolution
        .awaited_opening_place()
        .expect("the window asked where it opens");
    asked(&mut replies);

    rt.update(|window, _| window.open_workspace_picker());
    rt.frame(0.0);
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(request)) => Some(request),
            _ => None,
        })
        .expect("the picker asks for the Workspaces");
    let current = rt.state.model.landing().workspace().clone();
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request,
            listing: sample_workspace_listing(current),
        },
    );
    // Row 2 is `alpha`: 0 is Browse and 1 the current Workspace.
    press(&mut rt, "workspace-picker-row-2");
    let choice_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::WorkspacePicker,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("choosing a Workspace asks to resolve it");
    assert_eq!(
        rt.state.resolution.awaited_opening_place(),
        Some(opening_id),
        "a choice the Server may refuse leaves the window its opening place"
    );

    // Where the window would have opened arrives late, and shows nothing: the Landing still waits on `alpha`.
    let root = fixtures::workspace();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::Landing,
            request_id: opening_id,
            result: Ok(fixtures::in_a_repository(&root, &root, "main")),
        },
    );
    assert!(
        said_by(&rt, "reading-workspace-text")
            .unwrap()
            .ends_with("alpha")
    );
    assert!(find(&rt, "reading-resolving").is_some());

    let alpha = home_dir().join("alpha");
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::WorkspacePicker,
            request_id: choice_id,
            result: Ok(ResolvedWorkspace::directory(alpha.clone())),
        },
    );
    assert_eq!(rt.state.model.landing().workspace().path, alpha);
    assert_eq!(
        crate::testing::remembered(&mut replies),
        [LandingChoice::Workspace(LandingWorkspace {
            machine: LandingMachine::ThisMachine,
            workspace_id: rt.state.model.landing().workspace().id.clone(),
            path: alpha.clone(),
        })]
    );

    rt.update(|window, _| window.end_run());
    let mut replies = running(&mut rt);
    assert!(
        !asked(&mut replies).iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ResolveRecentWorkspace { .. })
        )),
        "the reader chose where to stand, so no later run asks where the window opens"
    );
    assert_eq!(rt.state.model.landing().workspace().path, alpha);
}

// ---- Worktree Selector and Removal Confirmation ----

#[test]
fn worktree_selector_shows_current_heading_new_worktree_and_arms_intent() {
    let (mut rt, mut replies) = on_repository_landing();
    announce_server_agent(&mut rt, Some("codex"));
    asked(&mut replies);
    // Open via clicking the Checkout State reading on Landing.
    press(&mut rt, "reading-checkout");
    assert_eq!(text_of(&rt, "worktree-picker-title"), worktree::TITLE);
    assert_eq!(rect(&rt, "worktree-picker-dialog").w, DIALOG_WIDTH);
    assert!(find(&rt, "worktree-picker-loading").is_some());

    let resolve_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::WorktreeList,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .expect("opening Worktree Selector asks to resolve repository");
    let (resolved, _) = sample_repository_with_linked();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::WorktreeList,
            request_id: resolve_id,
            result: Ok(resolved),
        },
    );

    assert!(find(&rt, "worktree-picker-current").is_some());
    assert_eq!(text_of(&rt, "worktree-picker-new-label"), "New worktree");
    assert_eq!(
        text_of(&rt, "worktree-picker-pull-request-label"),
        worktree::CHECK_OUT_PULL_REQUEST
    );
    assert_eq!(text_of(&rt, "worktree-picker-row-2-state"), "main");
    assert!(find(&rt, "worktree-picker-row-2-current").is_some());
    assert!(
        find(&rt, "worktree-picker-row-2-remove").is_none(),
        "main Worktree is not removable"
    );
    assert_eq!(
        text_of(&rt, "worktree-picker-row-3-state"),
        "feature/pickers (worktree)"
    );
    assert!(find(&rt, "worktree-picker-row-3-location").is_some());
    assert!(
        find(&rt, "worktree-picker-row-3-remove").is_some(),
        "linked Worktree is removable"
    );
    assert_eq!(focused(&rt).as_deref(), Some("worktree-picker-list"));

    // Choosing "New worktree" (first row, already highlighted) via Return arms the pending Worktree intent using the
    // Server's announced agent provider.
    send_key(&mut rt, Key::Enter, Mods::default());
    assert!(find(&rt, "worktree-picker-dialog").is_none());
    assert_eq!(focused(&rt).as_deref(), Some("composer"));
    assert_eq!(
        rt.state
            .model
            .landing()
            .new_worktree()
            .map(|intent| intent.provider.as_str()),
        Some("codex")
    );
    assert_eq!(
        said_by(&rt, "reading-worktree-intent-text").as_deref(),
        Some(crate::landing::NEW_WORKTREE_ON_SUBMIT)
    );

    // Pressing the pending Worktree intent reading re-opens Worktree Selector; choosing current Worktree clears intent.
    press(&mut rt, "reading-worktree-intent");
    let resolve_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::WorktreeList,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .unwrap();
    let (resolved, _) = sample_repository_with_linked();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::WorktreeList,
            request_id: resolve_id,
            result: Ok(resolved),
        },
    );
    press(&mut rt, "worktree-picker-row-2");
    assert!(find(&rt, "worktree-picker-dialog").is_none());
    assert!(find(&rt, "reading-worktree-intent").is_none());
}

#[test]
fn worktree_removal_shows_preview_facts_and_supports_remove_force_remove_and_cancel() {
    let (mut rt, mut replies) = on_repository_landing();
    let platform = rt.state.platform;
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorktreeList, tx);
    });
    rt.frame(0.0);
    let resolve_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::WorktreeList,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .unwrap();
    let (resolved, _) = sample_repository_with_linked();
    let repo = resolved.workspace.repository.as_deref().cloned().unwrap();
    let linked_summary = resolved.checkouts[1].clone();
    let linked = linked_summary.association.clone();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::WorktreeList,
            request_id: resolve_id,
            result: Ok(resolved),
        },
    );

    // Move to the linked Worktree and press ⌘D / Ctrl+D to preview removal.
    send_key(&mut rt, Key::Down, Mods::default());
    send_key(&mut rt, Key::Down, Mods::default());
    send_key(&mut rt, Key::Down, Mods::default());
    send_key(&mut rt, Key::Command('d'), primary(platform));

    let preview_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::PreviewCheckoutRemoval { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .expect("⌘D requests checkout removal preview");

    let preview = CheckoutRemovalPreview {
        target: CheckoutRemovalTarget {
            repository: repo,
            checkout: linked,
        },
        inspection: CheckoutRemovalInspection {
            checkout: linked_summary,
            tracked: vec!["a.rs".to_owned(), "b.rs".to_owned(), "c.rs".to_owned()],
            untracked: vec!["u.txt".to_owned()],
            ignored: vec![
                "i1".to_owned(),
                "i2".to_owned(),
                "i3".to_owned(),
                "i4".to_owned(),
            ],
            lock: Some("pinned".to_owned()),
            initialized_submodules: Vec::new(),
        },
        branch_outcome: CheckoutBranchOutcome::Retained,
        affected_sessions: 2,
        working_sessions: 0,
        pending_moves: 0,
    };
    hand(
        &mut rt,
        RuntimeEvent::CheckoutRemoval {
            request_id: preview_id,
            result: Ok(Box::new(RemoveCheckoutResult {
                preview: preview.clone(),
                removed: false,
                error: None,
            })),
        },
    );

    // Preview landing must NOT trigger any follow-up ResolveWorkspace ask.
    assert!(
        asked(&mut replies).is_empty(),
        "preview response must not fire spurious ResolveWorkspace"
    );

    // All preview facts and the three buttons are drawn in the same dialog.
    assert!(text_of(&rt, "worktree-removal-sessions").contains("2 affected sessions"));
    let files = text_of(&rt, "worktree-removal-files");
    assert!(
        files.contains("Tracked changes: 3")
            && files.contains("untracked: 1")
            && files.contains("ignored: 4"),
        "unexpected files line: {files}"
    );
    assert!(find(&rt, "worktree-removal-ignored-warning").is_some());
    assert!(text_of(&rt, "worktree-removal-lock").contains("pinned"));
    assert!(text_of(&rt, "worktree-removal-branch").contains("Branch retained"));
    let (expected_remove_hint, expected_force_hint) = match platform {
        Platform::Mac => ("⌘D", "⇧⌘D"),
        Platform::Windows | Platform::Linux => ("Ctrl+D", "Ctrl+Shift+D"),
    };
    assert_eq!(
        text_of(&rt, "worktree-removal-remove"),
        format!("{}\n{expected_remove_hint}", worktree::REMOVE)
    );
    assert_eq!(
        text_of(&rt, "worktree-removal-force"),
        format!("{}\n{expected_force_hint}", worktree::FORCE_REMOVE)
    );
    assert_eq!(
        text_of(&rt, "worktree-removal-cancel"),
        format!("{}\nEsc", worktree::CANCEL)
    );

    // Pressing Return on a force-required preview shows the cleanly formatted force-remove refusal and sends nothing.
    send_key(&mut rt, Key::Enter, Mods::default());
    let expected_hint = match platform {
        Platform::Mac => "action (⇧⌘D)",
        Platform::Windows | Platform::Linux => "action (Ctrl+Shift+D)",
    };
    assert!(
        text_of(&rt, "worktree-picker-error").contains(expected_hint),
        "unexpected refusal wording: {}",
        text_of(&rt, "worktree-picker-error")
    );
    assert!(asked(&mut replies).is_empty());

    // Cancel returns to the Worktree list without removing.
    press(&mut rt, "worktree-removal-cancel");
    assert!(find(&rt, "worktree-removal-preview").is_none());
    assert!(find(&rt, "worktree-picker-list").is_some());

    // A failed preview shows its error and fires NO follow-up ResolveWorkspace ask.
    press(&mut rt, "worktree-picker-row-3-remove");
    let failed_preview_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::PreviewCheckoutRemoval { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .unwrap();
    hand(
        &mut rt,
        RuntimeEvent::CheckoutRemoval {
            request_id: failed_preview_id,
            result: Err("worktree metadata unreadable".to_owned()),
        },
    );
    assert_eq!(
        text_of(&rt, "worktree-picker-error"),
        "worktree metadata unreadable"
    );
    assert!(
        asked(&mut replies).is_empty(),
        "failed removal response must not fire spurious ResolveWorkspace"
    );

    // Open preview again via row Remove button, then force remove via ⇧⌘D / Ctrl+Shift+D.
    press(&mut rt, "worktree-picker-row-3-remove");
    let preview_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::PreviewCheckoutRemoval { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .unwrap();
    hand(
        &mut rt,
        RuntimeEvent::CheckoutRemoval {
            request_id: preview_id,
            result: Ok(Box::new(RemoveCheckoutResult {
                preview: preview.clone(),
                removed: false,
                error: None,
            })),
        },
    );
    assert!(asked(&mut replies).is_empty());
    let mut force_mods = primary(platform);
    force_mods.shift = true;
    send_key(&mut rt, Key::Command('d'), force_mods);
    let (remove_id, force) = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::RemoveCheckout {
                request_id,
                request,
                ..
            }) => Some((request_id, request.force)),
            _ => None,
        })
        .expect("⇧⌘D confirms force removal");
    assert!(force, "force remove sets force=true");

    // Completing removal marks the Worktree removed in place, preserves its outcome line, and asks nothing further.
    hand(
        &mut rt,
        RuntimeEvent::CheckoutRemoval {
            request_id: remove_id,
            result: Ok(Box::new(RemoveCheckoutResult {
                preview,
                removed: true,
                error: None,
            })),
        },
    );
    assert!(asked(&mut replies).is_empty());
    assert!(
        text_of(&rt, "worktree-picker-error").contains("Worktree removed. Branch retained"),
        "outcome line preserved: {}",
        text_of(&rt, "worktree-picker-error")
    );
}

#[test]
fn new_worktree_refuses_inside_selector_when_server_names_no_agent() {
    let (mut rt, mut replies) = on_repository_landing();
    announce_server_agent(&mut rt, None);
    asked(&mut replies);

    press(&mut rt, "reading-checkout");
    let resolve_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ResolveWorkspace {
                surface: WorkspaceResolutionSurface::WorktreeList,
                request_id,
                ..
            }) => Some(request_id),
            _ => None,
        })
        .unwrap();
    let (resolved, _) = sample_repository_with_linked();
    hand(
        &mut rt,
        RuntimeEvent::WorkspaceResolved {
            origin: Origin::Local,
            surface: WorkspaceResolutionSurface::WorktreeList,
            request_id: resolve_id,
            result: Ok(resolved),
        },
    );

    send_key(&mut rt, Key::Enter, Mods::default());
    assert!(
        find(&rt, "worktree-picker-dialog").is_some(),
        "selector stays open on refusal"
    );
    assert_eq!(
        text_of(&rt, "worktree-picker-error"),
        "Choose an agent first"
    );
    assert!(rt.state.model.landing().new_worktree().is_none());
}

#[test]
fn worktree_selector_refuses_when_session_open_and_ignores_while_workspace_resolving() {
    let (mut rt, mut replies) = on_repository_landing();
    // Open a Session: Choose worktree must refuse on the composer line and open nothing.
    let session = fixtures::session();
    let snapshot = fixtures::snapshot(&session, "In progress");
    rt.update(move |w, _| fixtures::open(w, snapshot));
    rt.frame(0.0);
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorktreeList, tx);
    });
    rt.frame(0.0);
    assert!(find(&rt, "worktree-picker-dialog").is_none());
    assert_eq!(
        text_of(&rt, "composer-line"),
        "Start a new session before choosing a worktree"
    );
    assert!(asked(&mut replies).is_empty());

    // On Landing while a chosen Workspace is resolving: Choose worktree opens nothing.
    let (mut rt, mut replies) = on_repository_landing();
    rt.update(|w, tx| {
        w.resolution.begin_workspace_choice(
            Workspace::directory(home_dir().join("pending")),
            shaman_client_model::landing::LandedBy::Choice,
        );
        let _ = w.run_command(SemanticCommandId::WorktreeList, tx);
    });
    rt.frame(0.0);
    assert!(find(&rt, "worktree-picker-dialog").is_none());
    assert!(asked(&mut replies).is_empty());
}

// ---- Directory Browser ----

#[test]
fn directory_browser_path_up_tree_keys_hidden_toggle_and_esc_back_to_workspace_picker() {
    let (mut rt, mut replies) = on_repository_landing();
    let root = fixtures::workspace();
    let parent = home_dir();

    // Open Workspace Picker, then press Browse to step into Directory Browser.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorkspaceList, tx);
    });
    rt.frame(0.0);
    let ws_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req)) => Some(req),
            _ => None,
        })
        .unwrap();
    let current = rt.state.model.landing().workspace().clone();
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request: ws_req,
            listing: sample_workspace_listing(current),
        },
    );
    press(&mut rt, "workspace-picker-browse");
    assert_eq!(text_of(&rt, "directory-browser-title"), directory::TITLE);
    assert_eq!(rect(&rt, "directory-browser-dialog").w, DIALOG_WIDTH);
    assert_eq!(focused(&rt).as_deref(), Some("directory-browser-path"));

    let listing_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory { listing_id, .. }) => Some(listing_id),
            _ => None,
        })
        .expect("opening Directory Browser lists its starting directory");
    hand(
        &mut rt,
        RuntimeEvent::DirectoryListed {
            listing_id,
            result: Ok(DirectoryListing {
                root: root.clone(),
                parent: Some(parent.clone()),
                source_control: DirectorySourceControl::RepositoryRoot {
                    revision: Some(CheckoutRevision::Branch {
                        name: "main".to_owned(),
                        commit: None,
                    }),
                },
                children: vec![
                    ChildDirectory {
                        name: ".secret".to_owned(),
                        path: root.join(".secret"),
                        source_control: DirectorySourceControl::Plain,
                        hidden: true,
                    },
                    ChildDirectory {
                        name: "crates".to_owned(),
                        path: root.join("crates"),
                        source_control: DirectorySourceControl::Plain,
                        hidden: false,
                    },
                    ChildDirectory {
                        name: "docs".to_owned(),
                        path: root.join("docs"),
                        source_control: DirectorySourceControl::Plain,
                        hidden: false,
                    },
                ],
            }),
        },
    );

    let expected_enter_hint = match rt.state.platform {
        Platform::Mac => "↩",
        Platform::Windows | Platform::Linux => "Enter",
    };
    // Primary button names the focused directory ("Start in work"), and hidden child `.secret` is not shown yet.
    assert_eq!(
        text_of(&rt, "directory-browser-choose"),
        format!("Start in work\n{expected_enter_hint}")
    );
    assert_eq!(text_of(&rt, "directory-browser-row-1-name"), "crates");

    // From path field, ↓ walks the tree onto `crates` and updates the button label.
    send_key(&mut rt, Key::Down, Mods::default());
    assert_eq!(
        text_of(&rt, "directory-browser-choose"),
        format!("Start in crates\n{expected_enter_hint}")
    );

    // Alt+H toggles hidden directories so `.secret` appears in the tree.
    send_key(
        &mut rt,
        Key::Text("h".to_owned()),
        Mods {
            alt: true,
            ..Mods::default()
        },
    );
    assert!(rt.state.model.directory_browser().shows_hidden());
    assert_eq!(text_of(&rt, "directory-browser-row-1-name"), ".secret");

    // Way-up button moves to parent directory, lists it, and keeps focus in the path field.
    press(&mut rt, "directory-browser-up");
    assert_eq!(
        focused(&rt).as_deref(),
        Some("directory-browser-path"),
        "Up button preserves focus in the path field"
    );
    let parent_listing_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory {
                listing_id,
                request,
                ..
            }) => {
                assert_eq!(request.path, parent);
                Some(listing_id)
            }
            _ => None,
        })
        .expect("Up button lists parent directory");
    hand(
        &mut rt,
        RuntimeEvent::DirectoryListed {
            listing_id: parent_listing_id,
            result: Ok(DirectoryListing {
                root: parent.clone(),
                parent: parent.parent().map(PathBuf::from),
                source_control: DirectorySourceControl::Plain,
                children: vec![ChildDirectory {
                    name: "work".to_owned(),
                    path: root.clone(),
                    source_control: DirectorySourceControl::Plain,
                    hidden: false,
                }],
            }),
        },
    );

    // Tab with nothing partial typed moves focus directly from path field to the tree (no manual refocus!).
    send_key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused(&rt).as_deref(), Some("directory-browser-tree"));
    // Step down onto `work` (which stayed open beneath `parent` after Up): Space collapses it, then Space expands it
    // back using its cached listing.
    let rows_open = rt.state.model.directory_browser().rows().len();
    send_key(&mut rt, Key::Down, Mods::default());
    send_text(&mut rt, " ");
    let rows_collapsed = rt.state.model.directory_browser().rows().len();
    assert!(
        rows_collapsed < rows_open,
        "Space collapses the focused open directory row ({rows_collapsed} < {rows_open})"
    );
    send_text(&mut rt, " ");
    assert_eq!(
        rt.state.model.directory_browser().rows().len(),
        rows_open,
        "Space expands the focused cached directory row again"
    );
    // → steps into `work`'s first child, ← walks back up to root `parent`, and ← on root re-roots to `parent`'s parent
    // and immediately syncs `browser_path.text` before any listing arrives (or when cached).
    send_key(&mut rt, Key::Right, Mods::default());
    assert_eq!(
        text_of(&rt, "directory-browser-choose"),
        format!("Start in .secret\n{expected_enter_hint}")
    );
    send_key(&mut rt, Key::Left, Mods::default());
    assert_eq!(
        text_of(&rt, "directory-browser-choose"),
        format!("Start in work\n{expected_enter_hint}")
    );
    send_key(&mut rt, Key::Left, Mods::default());
    let path_before_up = rt.state.pickers.browser_path.text.clone();
    send_key(&mut rt, Key::Left, Mods::default());
    assert_ne!(
        rt.state.pickers.browser_path.text, path_before_up,
        "← on root re-roots upward and updates browser_path immediately"
    );
    assert_eq!(
        rt.state.pickers.browser_path.text,
        rt.state.model.directory_browser().field(),
        "← keeps browser_path synced with model"
    );

    // Esc returns to the Workspace Picker because Directory Browser was opened from it!
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(find(&rt, "directory-browser-dialog").is_none());
    assert!(find(&rt, "workspace-picker-dialog").is_some());
    assert_eq!(focused(&rt).as_deref(), Some("workspace-picker-search"));

    // ⌘O / Ctrl+O inside Workspace Picker steps back into Directory Browser too.
    let platform = rt.state.platform;
    send_key(&mut rt, Key::Command('o'), primary(platform));
    assert!(find(&rt, "directory-browser-dialog").is_some());
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(find(&rt, "workspace-picker-dialog").is_some());

    // Esc again closes Workspace Picker and returns keys to composer.
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(find(&rt, "workspace-picker-dialog").is_none());
    assert_eq!(focused(&rt).as_deref(), Some("composer"));
}

#[test]
fn directory_browser_tab_completes_partial_path_and_subdirectory_reading_opens_browser() {
    let root = fixtures::workspace();
    let subdir = root.join("crates");
    let (mut rt, mut replies) = landed_in(fixtures::in_a_repository(&root, &subdir, "main"));

    // Pressing the subdirectory reading on the Landing opens the Directory Browser rooted there.
    press(&mut rt, "reading-subdirectory");
    assert!(find(&rt, "directory-browser-dialog").is_some());
    let listing_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory {
                listing_id,
                request,
                ..
            }) => {
                assert_eq!(request.path, subdir);
                Some(listing_id)
            }
            _ => None,
        })
        .expect("pressing subdirectory reading lists that directory");
    hand(
        &mut rt,
        RuntimeEvent::DirectoryListed {
            listing_id,
            result: Ok(DirectoryListing {
                root: subdir.clone(),
                parent: Some(root.clone()),
                source_control: DirectorySourceControl::Plain,
                children: vec![ChildDirectory {
                    name: "shaman-desktop".to_owned(),
                    path: subdir.join("shaman-desktop"),
                    source_control: DirectorySourceControl::Plain,
                    hidden: false,
                }],
            }),
        },
    );

    // Typing a partial directory name and pressing Tab completes it in the path field rather than leaving the field.
    send_text(&mut rt, "sha");
    send_key(&mut rt, Key::Tab, Mods::default());
    assert_eq!(focused(&rt).as_deref(), Some("directory-browser-path"));
    assert!(
        rt.state
            .pickers
            .browser_path
            .text
            .contains("shaman-desktop"),
        "Tab completed partial path: {}",
        rt.state.pickers.browser_path.text
    );
}

#[test]
fn unreachable_remote_refuses_opening_pickers_on_the_composer_line() {
    let (mut rt, mut replies) = on_repository_landing();
    let studio = Origin::Remote("studio".to_owned());
    rt.update(|w, _| fixtures::landing_moved(w, studio.clone()));
    rt.frame(0.0);
    // Mark Remote "studio" unreachable as its catalog stream failing does.
    let failure =
        shaman_managed_client::ManagedEvent::Recovering(shaman_managed_client::RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::from_secs(1),
            unreachable: None,
        });
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio,
            event: failure,
        },
    );
    asked(&mut replies);

    press(&mut rt, "reading-workspace");
    assert!(find(&rt, "workspace-picker-dialog").is_none());
    assert!(text_of(&rt, "composer-line").contains("studio is unreachable"));
    assert!(asked(&mut replies).is_empty());

    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorktreeList, tx);
        let _ = w.run_command(SemanticCommandId::WorkspaceBrowse, tx);
    });
    rt.frame(0.0);
    assert!(find(&rt, "worktree-picker-dialog").is_none());
    assert!(find(&rt, "directory-browser-dialog").is_none());
}

#[test]
fn unreadable_checkout_state_reads_unavailable_and_is_inert() {
    let root = fixtures::workspace();
    let mut resolved = fixtures::in_a_repository(&root, &root, "main");
    resolved.checkouts[0].revision = None;
    resolved.checkouts[0].availability = SourceControlAvailability::Unavailable {
        reason: "git unreadable".to_owned(),
    };
    let (mut rt, mut replies) = landed_in(resolved);
    assert_eq!(
        said_by(&rt, "reading-checkout-text").as_deref(),
        Some("[unavailable]")
    );
    assert_eq!(element(&rt, "reading-checkout").role, "group");
    press(&mut rt, "reading-checkout");
    assert!(find(&rt, "worktree-picker-dialog").is_none());
    assert!(asked(&mut replies).is_empty());
}

#[test]
fn directory_browser_double_press_chooses_directory_and_standalone_esc_returns_to_composer() {
    let (mut rt, mut replies) = on_repository_landing();
    let root = fixtures::workspace();
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorkspaceBrowse, tx);
    });
    rt.frame(0.0);
    let listing_id = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListDirectory { listing_id, .. }) => Some(listing_id),
            _ => None,
        })
        .unwrap();
    hand(
        &mut rt,
        RuntimeEvent::DirectoryListed {
            listing_id,
            result: Ok(DirectoryListing {
                root: root.clone(),
                parent: Some(home_dir()),
                source_control: DirectorySourceControl::Plain,
                children: vec![ChildDirectory {
                    name: "notes".to_owned(),
                    path: root.join("notes"),
                    source_control: DirectorySourceControl::Plain,
                    hidden: false,
                }],
            }),
        },
    );

    // Double press on child row `notes` chooses it and starts resolving it on the Landing.
    double_press(&mut rt, "directory-browser-row-1");
    assert!(find(&rt, "directory-browser-dialog").is_none());
    assert_eq!(focused(&rt).as_deref(), Some("composer"));
    assert!(find(&rt, "reading-resolving").is_some());
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            surface: WorkspaceResolutionSurface::WorkspacePicker,
            request,
            ..
        }) if request.path == root.join("notes")
    )));

    // Standalone Escape returns straight to composer (not Workspace Picker).
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorkspaceBrowse, tx);
    });
    rt.frame(0.0);
    send_key(&mut rt, Key::Escape, Mods::default());
    assert!(find(&rt, "directory-browser-dialog").is_none());
    assert!(find(&rt, "workspace-picker-dialog").is_none());
    assert_eq!(focused(&rt).as_deref(), Some("composer"));
}

// ---- States of a place & Sidekick ----

#[test]
fn bare_repository_reading_opens_worktree_selector_and_unavailable_reading_is_inert() {
    // Bare repository: pressing "Choose a working copy to start a session" opens Worktree Selector.
    let (mut rt, mut replies) = landed_in(bare_resolved());
    assert_eq!(
        said_by(&rt, "reading-choose-working-copy-text").as_deref(),
        Some(crate::landing::CHOOSE_WORKING_COPY)
    );
    press(&mut rt, "reading-choose-working-copy");
    assert!(find(&rt, "worktree-picker-dialog").is_some());
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            surface: WorkspaceResolutionSurface::WorktreeList,
            ..
        })
    )));

    // Unavailable directory: reading is inert (pressing opens no picker).
    let mut unavailable = ResolvedWorkspace::directory(fixtures::workspace());
    unavailable.execution_status = ExecutionDirectoryStatus::Unavailable {
        reason: "directory missing".to_owned(),
    };
    let (mut rt, mut replies) = landed_in(unavailable);
    assert_eq!(
        said_by(&rt, "reading-unavailable-text").as_deref(),
        Some(crate::landing::UNAVAILABLE)
    );
    assert_eq!(element(&rt, "reading-unavailable").role, "group");
    press(&mut rt, "reading-unavailable");
    assert!(find(&rt, "worktree-picker-dialog").is_none());
    assert!(find(&rt, "workspace-picker-dialog").is_none());
    assert!(asked(&mut replies).is_empty());

    // Directory outside source control: reads Workspace alone.
    let plain = ResolvedWorkspace::directory(home_dir().join("scratch"));
    let (rt, _) = landed_in(plain);
    assert!(find(&rt, "reading-workspace").is_some());
    assert!(find(&rt, "reading-checkout").is_none());
    assert!(find(&rt, "reading-choose-working-copy").is_none());
}

#[test]
fn sidekick_landing_reads_sidekick_with_no_worktree_reading() {
    let Opened { mut rt, .. } = opened();
    pose(&mut rt, "landing-sidekick");
    assert_eq!(
        said_by(&rt, "reading-workspace-text").as_deref(),
        Some("Sidekick")
    );
    assert!(find(&rt, "reading-checkout").is_none());
    assert!(find(&rt, "reading-subdirectory").is_none());
    assert!(find(&rt, "reading-worktree-intent").is_none());
}

// ---- Remote ----

#[test]
fn toward_a_remote_each_dialog_names_it_and_lists_that_remotes_server() {
    let (mut rt, mut replies) = on_repository_landing();
    let studio = Origin::Remote("studio".to_owned());
    rt.update(|w, _| fixtures::landing_moved(w, studio.clone()));
    rt.frame(0.0);

    // Workspace Picker toward Remote: header names Remote, lists Remote's Server, and uses cross-OS workspace_paths.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorkspaceList, tx);
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "workspace-picker-origin"), "on studio");
    let ws_req = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListWorkspaces(req))
                if *req.origin() == Origin::Remote("studio".to_owned()) =>
            {
                Some(req)
            }
            _ => None,
        })
        .expect("Workspace Picker lists the Remote's Server");
    let win_project = Workspace::directory(PathBuf::from(r"C:\Users\jake\work\shaman"));
    hand(
        &mut rt,
        RuntimeEvent::WorkspacesListed {
            request: ws_req,
            listing: WorkspaceListing {
                revision: WorkspaceListingRevision {
                    run: Default::default(),
                    changes: 1,
                },
                workspace_paths: WorkspacePaths {
                    home: Some(r"C:\Users\jake".to_owned()),
                    style: PathStyle::Windows,
                    sidekick_workspace: Some(r"C:\Users\jake\.shaman\sidekick".to_owned()),
                },
                workspaces: vec![win_project],
            },
        },
    );
    let has_win_root = (0..4).any(|i| {
        said_by(&rt, &format!("workspace-picker-row-{i}-root")).as_deref() == Some(r"~\work\shaman")
    });
    assert!(
        has_win_root,
        "Windows Remote presents root with Windows path syntax"
    );

    // Directory Browser toward Remote.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorkspaceBrowse, tx);
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "directory-browser-origin"), "on studio");
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ListDirectory { origin, .. }) if *origin == Origin::Remote("studio".to_owned())
    )));

    // Worktree Selector toward Remote.
    rt.update(|w, tx| {
        let _ = w.run_command(SemanticCommandId::WorktreeList, tx);
    });
    rt.frame(0.0);
    assert_eq!(text_of(&rt, "worktree-picker-origin"), "on studio");
    assert!(asked(&mut replies).iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ResolveWorkspace {
            origin,
            surface: WorkspaceResolutionSurface::WorktreeList,
            ..
        }) if *origin == Origin::Remote("studio".to_owned())
    )));
}

#[test]
fn picker_and_landing_scenes_render_without_panicking() {
    let Opened { mut rt, .. } = opened();
    for scene in [
        "landing-bare",
        "landing-resolving",
        "landing-opening",
        "landing-sidekick",
        "workspace-picker",
        "workspace-picker-remote",
        "workspace-description",
        "worktree-picker",
        "worktree-removal",
        "directory-browser",
    ] {
        pose(&mut rt, scene);
        assert!(find(&rt, "window").is_some(), "{scene}");
    }
}
