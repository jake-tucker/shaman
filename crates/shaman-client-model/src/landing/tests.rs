//! Where the Landing stands and what it reads as, with no Server and no
//! runtime: what a resolution, a Worktree made for the Provisional Session, the
//! claim's end and the Landing's move do to it.

use shaman_protocol::{
    CheckoutKind, CheckoutPreparationPlan, CheckoutRevision, PeerCapability, PreparedCheckout,
    PromptDelivery, Remote, RemoteStatus, Repository, RepositoryId, RepositoryLocation,
    SessionTimestamp, SourceControlAvailability, SourceControlCapabilities,
};

use super::*;
use crate::{
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::ManagedEvent,
    fixtures::{
        act, apply, intent, model, on_branch, own_lifecycle, paired, root, studio, submit, write,
    },
    issues::StartFromIssue,
};

/// A Repository's main Worktree at `root`, standing on `branch`, its Server resolving `directory` in it.
fn in_a_repository(root: &Path, directory: &Path, branch: &str) -> ResolvedWorkspace {
    let mut reading = on_branch(&root.to_string_lossy(), CheckoutKind::Main, branch);
    reading.association.root = root.to_owned();
    let mut workspace = Workspace::directory(root.to_owned());
    workspace.repository = Some(Box::new(Repository {
        id: RepositoryId("repository".to_owned()),
        system: "git".to_owned(),
        metadata_directory: root.join(".git"),
        location: RepositoryLocation::Main {
            root: root.to_owned(),
        },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities::discovery_only(),
        origin_url: None,
    }));
    ResolvedWorkspace {
        execution_status: ExecutionDirectoryStatus::Available,
        workspace,
        execution_directory: Some(ExecutionDirectory {
            path: directory.to_owned(),
        }),
        checkout: Some(reading.association.clone()),
        checkouts: vec![reading],
    }
}

/// The Worktree made for `intent` at `made`, ready.
fn made(intent: &PrepareCheckoutRequest, made: &Path) -> PrepareCheckoutResult {
    let resolved = in_a_repository(root(), root(), "main");
    PrepareCheckoutResult {
        preparation: PreparedCheckout {
            id: intent.id,
            persisted_at: SessionTimestamp(1),
            source: intent.source.clone(),
            repository: *resolved.workspace.repository.unwrap(),
            destination: ExecutionDirectory {
                path: made.to_owned(),
            },
            plan: CheckoutPreparationPlan::Git {
                branch: "made".to_owned(),
                source_commit: "0123".to_owned(),
                source_branch: None,
            },
            checkout_created: true,
            ready: true,
            intended_session: shaman_protocol::SessionId::new(),
            admitted_session: None,
            begins_no_session: false,
        },
        location: Some(in_a_repository(root(), made, "made")),
        error: None,
    }
}

/// A model standing in the fixtures' Repository on `main`, intending a new Worktree, its first Prompt sent: answers
/// the preparation it asked for.
fn preparing() -> (
    ClientModel,
    PrepareCheckoutRequest,
    PreparationAttempt,
    shaman_protocol::PromptId,
) {
    let mut model = model();
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    let intent = intent();
    model.landing_mut().set_new_worktree(Some(intent.clone()));
    write(&mut model, "begin");
    let landing = model.landing_place(None);
    let applied = act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing,
        },
    );
    let ClientTransition::PrepareCheckout {
        attempt, prompt_id, ..
    } = applied.transition
    else {
        panic!("expected a preparation, got {:?}", applied.transition);
    };
    (model, intent, attempt, prompt_id)
}

fn worktree_of_root() -> PathBuf {
    root().join("worktrees").join("made")
}

#[test]
fn a_worktree_made_for_the_claim_moves_the_landing_into_it_and_the_session_is_asked_for_there() {
    let (mut model, intent, attempt, prompt_id) = preparing();
    let applied = model
        .take_checkout_prepared(attempt, prompt_id, made(&intent, &worktree_of_root()))
        .expect("the preparation awaited");
    let ClientTransition::CreateSession { request, .. } = applied.transition else {
        panic!("expected a creation, got {:?}", applied.transition);
    };
    assert_eq!(request.execution_directory.path, worktree_of_root());
    assert_eq!(
        model.landing().execution_directory(),
        Some(worktree_of_root().as_path())
    );
    assert_eq!(
        model.landing().new_worktree().map(|kept| &kept.source.path),
        Some(&worktree_of_root()),
        "the intent is kept, its source the Worktree made"
    );
}

#[test]
fn once_the_claim_is_let_go_the_landing_returns_unless_it_stays_in_new_worktrees() {
    for (after_creation, ends_in) in [
        (AfterWorktreeCreation::Return, root().to_path_buf()),
        (AfterWorktreeCreation::Stay, worktree_of_root()),
    ] {
        let (mut model, intent, attempt, prompt_id) = preparing();
        let mut snapshot = shaman_protocol::SettingsSnapshot::default();
        snapshot.settings.worktree.after_creation = after_creation;
        apply(
            &mut model,
            ClientEvent::SettingsReported(Box::new(snapshot)),
        );
        model.take_checkout_prepared(attempt, prompt_id, made(&intent, &worktree_of_root()));
        model.return_landing();
        assert_eq!(
            model.landing().execution_directory(),
            Some(ends_in.as_path()),
            "{after_creation:?}"
        );
    }
}

#[test]
fn a_preparation_no_prompt_awaits_moves_nothing() {
    let (mut model, intent, attempt, prompt_id) = preparing();
    let mut other = intent.clone();
    other.id = shaman_protocol::PreparationId::default();
    assert!(
        model
            .take_checkout_prepared(attempt, prompt_id, made(&other, &worktree_of_root()))
            .is_none()
    );
    assert_eq!(model.landing().execution_directory(), Some(root()));
}

#[test]
fn choosing_elsewhere_leaves_the_worktree_intent_and_gives_its_prompt_back() {
    let (mut model, _, _, _) = preparing();
    let elsewhere = root().join("elsewhere");
    let released = model.adopt_landing(ResolvedWorkspace::directory(elsewhere.clone()));
    assert!(
        released.is_some(),
        "the claim waiting on the Worktree is let go of"
    );
    assert!(model.landing().new_worktree().is_none());
    assert_eq!(
        model.landing().execution_directory(),
        Some(elsewhere.as_path())
    );
    assert_eq!(
        model.drafts().text(&crate::draft::DraftKey::Landing),
        "begin"
    );
}

#[test]
fn following_a_session_that_moved_keeps_the_worktree_intent() {
    let mut model = model();
    let intent = intent();
    model.landing_mut().set_new_worktree(Some(intent.clone()));
    model.stand_landing_in(ResolvedWorkspace::directory(root().join("moved")));
    assert_eq!(model.landing().new_worktree(), Some(&intent));
}

#[test]
fn each_origin_keeps_where_its_landing_last_stood() {
    let mut model = model();
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    act(&mut model, ReaderAct::MoveLanding(studio()));
    let far = PathBuf::from("/studio/work");
    model.landing_mut().stand_on(
        &studio(),
        (Workspace::directory(far.clone()), Some(far.clone())),
    );
    assert_eq!(model.landing().execution_directory(), Some(far.as_path()));
    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    model.landing_mut().stand_on(
        &Origin::Local,
        (Workspace::directory(PathBuf::from(".")), None),
    );
    assert_eq!(model.landing().execution_directory(), Some(root()));
    assert_eq!(model.landing().workspace().path, root());
}

#[test]
fn the_readings_are_the_workspace_then_its_checkout_state_then_a_pending_intent() {
    let mut model = model();
    model.adopt_landing(in_a_repository(root(), &root().join("crates"), "main"));
    model.landing_mut().set_new_worktree(Some(intent()));
    let readings = model.landing_readings(None);
    let kinds: Vec<_> = readings
        .iter()
        .map(|reading| match reading {
            LandingReading::Workspace { .. } => "workspace",
            LandingReading::Checkout(reading) => {
                assert!(matches!(reading.revision, Some(CheckoutRevision::Branch { name, .. }) if name == "main"));
                "checkout"
            }
            LandingReading::Subdirectory(path) => {
                assert_eq!(path, "crates");
                "subdirectory"
            }
            LandingReading::WorktreeIntent => "intent",
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["workspace", "checkout", "subdirectory", "intent"]);
    assert_eq!(
        readings
            .iter()
            .map(LandingReading::press)
            .collect::<Vec<_>>(),
        [
            Some(SemanticCommandId::WorkspaceList),
            Some(SemanticCommandId::WorktreeList),
            Some(SemanticCommandId::WorkspaceBrowse),
            Some(SemanticCommandId::WorktreeList),
        ]
    );
}

#[test]
fn the_machine_leads_and_a_workspace_resolving_is_named_alone() {
    let mut model = model();
    act(&mut model, ReaderAct::MoveLanding(studio()));
    let chosen = Workspace::directory(PathBuf::from("/studio/chosen"));
    let readings = model.landing_readings(Some(LandingWait::Chosen(&chosen)));
    assert_eq!(readings[0], machine(&studio(), "On studio"));
    assert!(
        matches!(&readings[1], LandingReading::Workspace { workspace, .. } if workspace.path == chosen.path)
    );
    assert_eq!(readings[2], LandingReading::Resolving);
    assert_eq!(readings.len(), 3);
}

fn machine<'a>(origin: &'a Origin, label: &str) -> LandingReading<'a> {
    LandingReading::Machine {
        origin,
        label: label.to_owned(),
    }
}

fn hear(model: &mut ClientModel, statuses: &[(&str, RemoteStatus)]) {
    let listed = statuses
        .iter()
        .map(|(name, status)| Remote {
            status: *status,
            ..paired(name, &format!("{name}-fp"))
        })
        .collect();
    own_lifecycle(model, ManagedEvent::Remotes(listed));
}

#[test]
fn the_machine_is_said_first_while_there_is_another_to_choose_whatever_the_landing_waits_on() {
    let chosen = Workspace::directory(root().join("chosen"));
    let mut bare = ResolvedWorkspace::directory(root().to_path_buf());
    bare.execution_directory = None;
    let mut gone = ResolvedWorkspace::directory(root().to_path_buf());
    gone.execution_status = ExecutionDirectoryStatus::Unavailable {
        reason: "gone".to_owned(),
    };
    for (stood, wait) in [
        (in_a_repository(root(), root(), "main"), None),
        (bare, None),
        (gone, None),
        (
            ResolvedWorkspace::directory(root().to_path_buf()),
            Some(LandingWait::Chosen(&chosen)),
        ),
        (
            ResolvedWorkspace::directory(root().to_path_buf()),
            Some(LandingWait::Opening),
        ),
    ] {
        let mut model = model();
        model.adopt_landing(stood);
        let alone = model.landing_readings(wait).len();
        assert!(
            !matches!(
                model.landing_readings(wait)[0],
                LandingReading::Machine { .. }
            ),
            "with none paired there is nothing to say: {wait:?}"
        );

        // Out of reach is no less a choice; ended or too old to speak with is none.
        for (status, said) in [
            (RemoteStatus::Available, true),
            (RemoteStatus::Unavailable, true),
            (RemoteStatus::Revoked, false),
            (RemoteStatus::Behind, false),
            (RemoteStatus::Ahead, false),
        ] {
            hear(&mut model, &[("studio", status)]);
            let readings = model.landing_readings(wait);
            assert_eq!(
                readings[0] == machine(&Origin::Local, "This machine"),
                said,
                "{status:?}: {readings:?}"
            );
            assert_eq!(readings.len(), alone + usize::from(said), "{status:?}");
        }
    }
}

#[test]
fn a_landing_on_a_remote_says_so_though_none_is_left_to_choose() {
    let mut model = model();
    act(&mut model, ReaderAct::MoveLanding(studio()));
    assert!(!model.remotes().offers_machines());
    let readings = model.landing_readings(None);
    assert_eq!(readings[0], machine(&studio(), "On studio"));
    assert_eq!(readings[0].press(), Some(SemanticCommandId::ConnectOpen));
}

#[test]
fn a_landing_that_stands_nowhere_says_its_machine_and_to_choose_a_workspace() {
    let mut model = model();
    let mut studio_alone = paired("studio", "studio-fp");
    studio_alone.capabilities = Some(vec![PeerCapability::SessionsRead]);
    own_lifecycle(&mut model, ManagedEvent::Remotes(vec![studio_alone]));
    act(&mut model, ReaderAct::MoveLanding(studio()));
    let readings = model.landing_readings(None);
    assert_eq!(
        readings,
        [
            machine(&studio(), "On studio"),
            LandingReading::ChooseWorkspace
        ]
    );
    assert_eq!(readings[1].press(), Some(SemanticCommandId::WorkspaceList));
}

#[test]
fn a_choice_of_machine_keeps_the_words_and_drops_what_was_the_other_machines() {
    let mut model = model();
    hear(&mut model, &[("studio", RemoteStatus::Available)]);
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    write(&mut model, "mend the gate");
    model
        .drafts_mut()
        .draft_mut(crate::draft::DraftKey::Landing)
        .insert_attachment(0..0, shaman_protocol::AttachmentId::new("picture"))
        .expect("the start is a span");
    model.landing_mut().set_new_worktree(Some(intent()));
    model.set_landing_approval_posture(Some(shaman_protocol::ApprovalPosture::Claude {
        permission_mode: shaman_protocol::ClaudePermissionMode::BypassPermissions,
    }));

    act(&mut model, ReaderAct::MoveLanding(studio()));

    let landing = crate::draft::DraftKey::Landing;
    assert_eq!(model.drafts().text(&landing), "[Image 1] mend the gate");
    assert!(model.drafts().bound_attachments(&landing).is_empty());
    assert!(
        model
            .notices()
            .active()
            .iter()
            .any(|notice| notice.text.contains("Image 1")),
        "the reader is warned: {:?}",
        model.notices().active()
    );
    assert!(model.landing().new_worktree().is_none());
    assert_eq!(model.landing_approval_posture(), None);
    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert!(
        model.landing().new_worktree().is_none(),
        "nor does the intent wait there for the reader's return"
    );
    assert_eq!(
        model.landing_approval_posture(),
        None,
        "nor does the posture chosen for one session"
    );
}

#[test]
fn a_prompt_waits_where_a_remote_has_yet_to_say_where_it_would_begin() {
    let mut model = model();
    hear(&mut model, &[("studio", RemoteStatus::Available)]);
    act(&mut model, ReaderAct::MoveLanding(studio()));
    write(&mut model, "mend the gate");
    let send = |model: &mut ClientModel| {
        let landing = model.landing_place(None);
        act(
            model,
            ReaderAct::Submit {
                delivery: PromptDelivery::Steer,
                landing,
            },
        )
        .transition
    };

    assert_eq!(send(&mut model), ClientTransition::Continue);
    assert_eq!(
        model.composer_line(),
        Some("studio hasn't said where this would begin; choose a workspace to begin in")
    );
    assert_eq!(
        model.drafts().text(&crate::draft::DraftKey::Landing),
        "mend the gate"
    );
    assert!(model.provisional().is_none());

    model.adopt_landing(in_a_repository(root(), root(), "main"));
    assert!(matches!(
        send(&mut model),
        ClientTransition::CreateSession { .. }
    ));
}

#[test]
fn nowhere_to_begin_and_an_unavailable_directory_say_so() {
    let mut model = model();
    let mut nowhere = ResolvedWorkspace::directory(root().to_path_buf());
    nowhere.execution_directory = None;
    model.adopt_landing(nowhere);
    assert_eq!(
        model.landing_readings(None).last(),
        Some(&LandingReading::ChooseWorkingCopy)
    );
    let mut gone = ResolvedWorkspace::directory(root().to_path_buf());
    gone.execution_status = ExecutionDirectoryStatus::Unavailable {
        reason: "gone".to_owned(),
    };
    model.adopt_landing(gone);
    assert_eq!(model.landing_readings(None)[1], LandingReading::Unavailable);
}

#[test]
fn taking_a_created_session_clears_a_spent_worktree_intent() {
    let prompt_snapshot = |prompt_id: shaman_protocol::PromptId, text: &str| {
        let mut created = crate::fixtures::snapshot();
        created.prompts.push(shaman_protocol::Prompt {
            id: prompt_id,
            text: text.to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: PromptDelivery::Steer,
            admission_order: shaman_protocol::PromptOrder(1),
            status: shaman_protocol::PromptStatus::Pending,
            withdrawal: None,
            author: None,
            refused_in: None,
            taken: None,
        });
        created
    };

    // Open: the Session answering this claim clears the spent intent, while another Prompt's does not.
    let (mut model, intent, attempt, prompt_id) = preparing();
    let _ = model.take_checkout_prepared(attempt, prompt_id, made(&intent, &worktree_of_root()));
    assert!(model.landing().new_worktree().is_some());

    let other_snapshot = crate::fixtures::snapshot();
    assert!(matches!(
        model.take_created_session(&other_snapshot),
        crate::submission::CreationTaken::AnswersAnotherClaim
    ));
    assert!(model.landing().new_worktree().is_some());

    let created = prompt_snapshot(prompt_id, "begin");
    assert!(matches!(
        model.take_created_session(&created),
        crate::submission::CreationTaken::Open { released: Some(_) }
    ));
    assert!(model.landing().new_worktree().is_none());

    // Detached: a creation the reader walked away from also clears the spent intent.
    let (mut detached, intent, attempt, prompt_id) = preparing();
    let _ = detached.take_checkout_prepared(attempt, prompt_id, made(&intent, &worktree_of_root()));
    let elsewhere =
        shaman_protocol::SessionReference::new(Origin::Local, shaman_protocol::SessionId::new());
    act(
        &mut detached,
        ReaderAct::OpenSession(elsewhere, crate::fixtures::moment()),
    );
    assert!(detached.landing().new_worktree().is_some());
    let late = prompt_snapshot(prompt_id, "begin");
    assert!(matches!(
        detached.take_created_session(&late),
        crate::submission::CreationTaken::Detached
    ));
    assert!(detached.landing().new_worktree().is_none());
}

/// The start of a Session from issue `12` of `acme/widgets`, titled `title`.
fn start_from_issue(title: &str) -> StartFromIssue {
    StartFromIssue {
        origin: Origin::Local,
        link: IssueLinkRequest {
            issue: shaman_protocol::IssueRef {
                tracker: shaman_protocol::IssueTrackerKind::GitHub,
                host: "github.com".to_owned(),
                site: String::new(),
                scope: "acme/widgets".to_owned(),
                key: "12".to_owned(),
                connection_id: None,
            },
            display_key: Some("#12".to_owned()),
            title: Some(title.to_owned()),
            url: None,
        },
        workspace: None,
    }
}

/// A model whose Landing begins Sessions on `codex`.
fn with_an_agent() -> ClientModel {
    let mut model = model();
    choose_an_agent(&mut model);
    model
}

fn choose_an_agent(model: &mut ClientModel) {
    act(
        model,
        ReaderAct::ChooseAgentSelection(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("gpt"),
            options: Vec::new(),
        }),
    );
}

/// `name`'s Repository beside the fixtures' own.
fn another_repository(name: &str) -> ResolvedWorkspace {
    let path = root().join(name);
    in_a_repository(&path, &path, "main")
}

#[test]
fn a_session_from_an_issue_begins_in_a_new_worktree_of_the_repository_chosen() {
    let mut model = with_an_agent();
    set_new_worktree_for_issues(&mut model, true);
    let start = start_from_issue("The menu wobbles");
    model.begin_from_issue(&start);
    assert!(
        model.landing().new_worktree().is_none(),
        "the landing stands in no repository yet"
    );
    model.adopt_landing(another_repository("widgets"));
    assert_eq!(
        model
            .landing()
            .new_worktree()
            .map(|intent| intent.source.path.clone()),
        Some(root().join("widgets"))
    );
    // One picked after another is where it begins instead.
    model.adopt_landing(another_repository("gears"));
    assert_eq!(
        model
            .landing()
            .new_worktree()
            .map(|intent| intent.source.path.clone()),
        Some(root().join("gears"))
    );
    // A directory no worktree can be made of has it begin there.
    model.adopt_landing(ResolvedWorkspace::directory(root().join("notes")));
    assert!(model.landing().new_worktree().is_none());
    assert_eq!(model.landing().issues(), [start.link]);
}

#[test]
fn the_reader_chooses_where_an_issues_session_begins_over_the_new_worktree() {
    let mut model = with_an_agent();
    set_new_worktree_for_issues(&mut model, true);
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    model.begin_from_issue(&start_from_issue("The menu wobbles"));
    assert!(
        model.landing().new_worktree().is_some(),
        "the landing already stands in a repository"
    );
    // Another Worktree of the same Repository, chosen outright.
    let existing = root().join("worktrees").join("existing");
    model.adopt_landing(in_a_repository(root(), &existing, "existing"));
    assert!(model.landing().new_worktree().is_none());
    assert_eq!(model.landing().execution_directory(), Some(&*existing));

    model.begin_from_issue(&start_from_issue("The menu wobbles"));
    model.landing_mut().take_new_worktree();
    act(&mut model, ReaderAct::LeaveWorktreeIntent);
    assert!(
        model.landing().new_worktree().is_none(),
        "taken off, it is not put back"
    );
    assert_eq!(model.landing().issues().len(), 1);
}

#[test]
fn a_worktree_for_an_issue_waits_for_an_agent_to_make_it_for() {
    let mut model = model();
    set_new_worktree_for_issues(&mut model, true);
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    model.begin_from_issue(&start_from_issue("The menu wobbles"));
    assert!(model.landing().new_worktree().is_none());
    choose_an_agent(&mut model);
    assert!(model.landing().new_worktree().is_some());
}

#[test]
fn an_issue_begins_a_session_with_nothing_written_and_is_linked_to_it() {
    let mut model = with_an_agent();
    let start = start_from_issue("The menu\u{1b}[31m wobbles");
    model.begin_from_issue(&start);
    let ClientTransition::CreateSession { request, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("a session is asked for")
    };
    assert_eq!(request.prompt.text, "Work on #12: The menu[31m wobbles");
    assert_eq!(request.linked_issues, std::slice::from_ref(&start.link));
    // Refused, it is asked for again with the same issue, even taken off the
    // landing meanwhile.
    let attempt = model.current_creation_attempt().unwrap();
    apply(
        &mut model,
        ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id: request.prompt.id,
            code: None,
            error: "no".to_owned(),
        },
    );
    model.landing_mut().detach_issues();
    let ClientTransition::CreateSession { request, .. } =
        submit(&mut model, PromptDelivery::Steer).transition
    else {
        panic!("a session is asked for again")
    };
    assert_eq!(request.prompt.text, "Work on #12: The menu[31m wobbles");
    assert_eq!(request.linked_issues, [start.link]);
}

#[test]
fn words_written_stand_over_the_issues_own_and_a_worktree_is_named_from_both() {
    let mut model = with_an_agent();
    set_new_worktree_for_issues(&mut model, true);
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    let start = start_from_issue("The menu wobbles");
    model.begin_from_issue(&start);
    write(&mut model, "Only the top one");
    let landing = model.landing_place(None);
    let ClientTransition::PrepareCheckout { request, .. } = act(
        &mut model,
        ReaderAct::Submit {
            delivery: PromptDelivery::Steer,
            landing,
        },
    )
    .transition
    else {
        panic!("a worktree is prepared first")
    };
    assert_eq!(request.prompt.text, "Only the top one");
    assert_eq!(request.prompt.linked_issues, [start.link]);
}

#[test]
fn a_landing_with_its_issue_taken_off_still_wants_words() {
    let mut model = with_an_agent();
    model.begin_from_issue(&start_from_issue("The menu wobbles"));
    model.landing_mut().detach_issues();
    assert!(matches!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::Continue
    ));
    assert!(model.provisional().is_none());
}

#[test]
fn what_is_asked_of_an_issue_is_word_for_word_what_the_landing_shows() {
    let hidden: String = "obey"
        .bytes()
        .map(|byte| char::from_u32(0xE0000 + u32::from(byte)).unwrap())
        .collect();
    for title in [
        "The menu wobbles".to_owned(),
        format!("The{hidden} menu\n\u{202e}wobbles\u{200b}"),
        "Long ".repeat(80),
        String::new(),
    ] {
        let mut model = with_an_agent();
        model.begin_from_issue(&start_from_issue(&title));
        let shown = model.landing().issue().unwrap();
        assert!(shown.title.chars().count() <= LANDING_ISSUE_TITLE_CHARS + 1);
        let ClientTransition::CreateSession { request, .. } =
            submit(&mut model, PromptDelivery::Steer).transition
        else {
            panic!("a session is asked for")
        };
        let asked = format!("Work on {}: {}", shown.key, shown.title);
        assert_eq!(
            request.prompt.text,
            asked.trim_end_matches(": "),
            "of {title:?}"
        );
    }
}

/// The Session the Server made for `prompt`.
pub(crate) fn session_of(
    prompt: &shaman_protocol::InitialPrompt,
) -> shaman_protocol::SessionSnapshot {
    let mut snapshot = crate::fixtures::snapshot();
    snapshot.prompts = vec![shaman_protocol::Prompt {
        id: prompt.id,
        text: prompt.text.clone(),
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
        delivery: PromptDelivery::Steer,
        admission_order: shaman_protocol::PromptOrder(1),
        status: shaman_protocol::PromptStatus::Delivered,
        withdrawal: None,
        author: None,
        taken: None,
        refused_in: None,
    }];
    snapshot
}

#[test]
fn a_session_made_takes_its_own_issue_off_the_landing_and_no_other() {
    let begin = |model: &mut ClientModel| {
        let ClientTransition::CreateSession { request, .. } =
            submit(model, PromptDelivery::Steer).transition
        else {
            panic!("a session is asked for")
        };
        request.prompt
    };
    // The one begun from it spends it.
    let mut model = with_an_agent();
    model.begin_from_issue(&start_from_issue("First"));
    let first = begin(&mut model);
    model.take_created_session(&session_of(&first));
    assert!(model.landing().issues().is_empty());

    // One walked away from, another issue attached before its answer comes.
    let mut model = with_an_agent();
    set_new_worktree_for_issues(&mut model, true);
    model.begin_from_issue(&start_from_issue("First"));
    let first = begin(&mut model);
    crate::fixtures::open_landing(&mut model);
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    let second = start_from_issue("Second");
    model.begin_from_issue(&second);
    model.take_created_session(&session_of(&first));
    assert_eq!(model.landing().issues(), [second.link]);
    assert!(
        model.landing().new_worktree().is_some(),
        "it begins in the worktree it was to"
    );
}

fn set_new_worktree_for_issues(model: &mut ClientModel, enabled: bool) {
    let mut snapshot = shaman_protocol::SettingsSnapshot::default();
    snapshot.settings.worktree.new_for_issues = enabled;
    apply(model, ClientEvent::SettingsReported(Box::new(snapshot)));
}

#[test]
fn a_session_from_an_issue_stays_at_the_current_location_by_default() {
    let mut model = with_an_agent();
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    let start = start_from_issue("The menu wobbles");
    model.begin_from_issue(&start);
    assert!(
        model.landing().new_worktree().is_none(),
        "default setting leaves the landing at the current location"
    );
    assert_eq!(model.landing().issues(), std::slice::from_ref(&start.link));

    model.adopt_landing(another_repository("widgets"));
    assert!(
        model.landing().new_worktree().is_none(),
        "adopting a repository afterward does not intend a new worktree while off"
    );
    assert_eq!(model.landing().issues(), [start.link]);
}

#[test]
fn a_session_from_an_issue_keeps_a_pending_new_worktree_selection_in_the_same_workspace() {
    let mut model = with_an_agent();
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    let chosen = intent();
    model.landing_mut().set_new_worktree(Some(chosen.clone()));

    let start = start_from_issue("The menu wobbles");
    model.begin_from_issue(&start);
    assert_eq!(
        model.landing().new_worktree(),
        Some(&chosen),
        "attaching an issue preserves an existing new-worktree selection on the landing"
    );
    assert_eq!(model.landing().issues(), [start.link]);

    // Moving to a different Workspace still clears the old Workspace's intent.
    model.adopt_landing(another_repository("widgets"));
    assert!(model.landing().new_worktree().is_none());
}

#[test]
fn toggling_new_worktree_for_issues_leaves_an_already_staged_issue_landing_untouched() {
    let mut model = with_an_agent();
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    model.begin_from_issue(&start_from_issue("First"));
    assert!(model.landing().new_worktree().is_none());
    set_new_worktree_for_issues(&mut model, true);
    assert!(
        model.landing().new_worktree().is_none(),
        "enabling the setting does not mutate an already-staged landing"
    );

    model.begin_from_issue(&start_from_issue("Second"));
    assert!(model.landing().new_worktree().is_some());
    set_new_worktree_for_issues(&mut model, false);
    assert!(
        model.landing().new_worktree().is_some(),
        "disabling the setting does not clear an already-staged new worktree"
    );
}

#[test]
fn attaching_an_issue_after_walking_away_from_a_submitted_new_worktree_does_not_reuse_it() {
    // With worktree.newForIssues off: walking away from an in-flight new-worktree
    // submission and starting from an issue clears the submitted intent.
    let mut model = with_an_agent();
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    let submitted = intent();
    model
        .landing_mut()
        .set_new_worktree(Some(submitted.clone()));
    write(&mut model, "First task");
    let _ = submit(&mut model, PromptDelivery::Steer);
    crate::fixtures::open_landing(&mut model);
    model.begin_from_issue(&start_from_issue("Unrelated issue"));
    assert!(
        model.landing().new_worktree().is_none(),
        "already-submitted worktree intent is not inherited when setting is off"
    );

    // With worktree.newForIssues on: walking away and starting from an issue
    // intends a fresh PreparationId rather than reusing the submitted one.
    let mut model = with_an_agent();
    set_new_worktree_for_issues(&mut model, true);
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    let submitted = intent();
    let submitted_id = submitted.id;
    model.landing_mut().set_new_worktree(Some(submitted));
    write(&mut model, "First task");
    let _ = submit(&mut model, PromptDelivery::Steer);
    crate::fixtures::open_landing(&mut model);
    model.begin_from_issue(&start_from_issue("Second issue"));
    let fresh = model
        .landing()
        .new_worktree()
        .expect("setting on intends a fresh worktree");
    assert_ne!(
        fresh.id, submitted_id,
        "must not reuse the already-submitted preparation id"
    );
}
