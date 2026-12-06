//! Where the Landing stands and what it reads as, with no Server and no runtime: what a resolution, a Worktree made for
//! the Provisional Session, the claim's end and a turned Outlook do to it.

use shaman_protocol::{
    CheckoutKind, CheckoutPreparationPlan, CheckoutRevision, PreparedCheckout, PromptDelivery,
    Repository, RepositoryId, RepositoryLocation, SessionTimestamp, SourceControlAvailability,
    SourceControlCapabilities,
};

use super::*;
use crate::{
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    fixtures::{act, apply, intent, model, on_branch, root, studio, write},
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
fn each_outlook_keeps_where_its_landing_last_stood() {
    let mut model = model();
    model.adopt_landing(in_a_repository(root(), root(), "main"));
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    let far = PathBuf::from("/studio/work");
    model.landing_mut().turn_to(
        &studio(),
        (Workspace::directory(far.clone()), Some(far.clone())),
    );
    assert_eq!(model.landing().execution_directory(), Some(far.as_path()));
    act(&mut model, ReaderAct::TurnOutlook(Outlook::Local));
    model.landing_mut().turn_to(
        &Outlook::Local,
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
fn a_remote_leads_and_a_workspace_resolving_is_named_alone() {
    let mut model = model();
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    let chosen = Workspace::directory(PathBuf::from("/studio/chosen"));
    let readings = model.landing_readings(Some(LandingWait::Chosen(&chosen)));
    assert!(matches!(readings[0], LandingReading::Remote("studio")));
    assert!(
        matches!(&readings[1], LandingReading::Workspace { workspace, .. } if workspace.path == chosen.path)
    );
    assert_eq!(readings[2], LandingReading::Resolving);
    assert_eq!(readings.len(), 3);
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
        shaman_protocol::SessionReference::new(Outlook::Local, shaman_protocol::SessionId::new());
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
