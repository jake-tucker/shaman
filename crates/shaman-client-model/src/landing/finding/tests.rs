//! Where the Landing comes to stand on the machine it is moved to, sent to or
//! launched on, step by step, with no Server and no runtime.

use std::path::{Path, PathBuf};

use shaman_protocol::{
    ExecutionDirectoryStatus, LandingChoice, LandingMachine, LandingMemory, LandingWorkspace,
    PeerCapability, Remote, RemoteStatus, Repository, RepositoryId, RepositoryLocation, SessionId,
    SessionListItem, SourceControlAvailability, SourceControlCapabilities, WorkspaceListing,
    WorkspaceListingRevision, WorkspacePaths, WorkspaceUnavailability,
};

use super::*;
use crate::{
    entrance::{Applied, ClientTransition, ReaderAct},
    events::ManagedEvent,
    fixtures::{act, catalog, model, own_lifecycle, paired, recovering, root, studio},
    sidebar::tests::summary,
};

const WIDGET: &str = "git@host:acme/widget.git";

fn laptop() -> Origin {
    Origin::Remote("laptop".to_owned())
}

fn key(name: &str) -> String {
    format!("{name}-fp")
}

fn hear_remotes(model: &mut ClientModel, remotes: Vec<Remote>) {
    let _ = model.sidebar_mut().take_remotes(&remotes);
    own_lifecycle(model, ManagedEvent::Remotes(remotes));
}

/// A model paired with studio and laptop, standing in `stood` on this
/// machine, which its Server has listed nothing else beside.
fn standing_in(stood: Workspace) -> ClientModel {
    let mut model = model();
    hear_remotes(
        &mut model,
        ["studio", "laptop"]
            .map(|name| paired(name, &key(name)))
            .to_vec(),
    );
    stand(&mut model, stood);
    model
}

/// `name`, a Workspace directly within the fixtures' root.
fn directory(name: &str) -> Workspace {
    Workspace::directory(root().join(name))
}

/// `name`, a Repository Cloned from `url`.
fn cloned(name: &str, url: &str) -> Workspace {
    let mut workspace = directory(name);
    workspace.repository = Some(Box::new(Repository {
        id: RepositoryId(name.to_owned()),
        system: "git".to_owned(),
        metadata_directory: workspace.path.join(".git"),
        location: RepositoryLocation::Main {
            root: workspace.path.clone(),
        },
        availability: SourceControlAvailability::Available,
        capabilities: SourceControlCapabilities::discovery_only(),
        origin_url: Some(url.to_owned()),
    }));
    workspace
}

fn resolved(workspace: Workspace) -> ResolvedWorkspace {
    ResolvedWorkspace {
        workspace: workspace.clone(),
        ..ResolvedWorkspace::directory(workspace.path)
    }
}

fn stand(model: &mut ClientModel, workspace: Workspace) {
    model.adopt_landing(resolved(workspace));
}

/// `origin`'s Server lists `workspaces`.
pub(crate) fn list(model: &mut ClientModel, origin: &Origin, workspaces: Vec<Workspace>) {
    catalog(
        model,
        origin,
        ManagedEvent::WorkspaceListing(WorkspaceListing {
            revision: WorkspaceListingRevision {
                run: Default::default(),
                changes: 1,
            },
            workspace_paths: WorkspacePaths::default(),
            workspaces,
        }),
    );
}

/// `origin`'s Server answers with `sessions`, the most recently active first,
/// each the Workspace it works in.
pub(crate) fn list_sessions(model: &mut ClientModel, origin: &Origin, sessions: Vec<&str>) {
    let remotes = model.remotes().listed().to_vec();
    let sidebar = model.sidebar_mut();
    let _ = sidebar.take_remotes(&remotes);
    sidebar.catch_up_origin(origin.clone());
    let asked = sidebar
        .take_listing_requests()
        .into_iter()
        .find(|asked| asked.origin() == origin)
        .expect("its Sessions may be read");
    let listed: Vec<SessionListItem> = sessions
        .into_iter()
        .map(|worked_in| summary(SessionId::new(), "Work", worked_in))
        .collect();
    sidebar.load(&asked, listed);
}

fn choose_machine(model: &mut ClientModel, origin: Origin) {
    act(model, ReaderAct::MoveLanding(origin));
}

/// The reader chooses `workspace`, on the machine the Landing stands on.
fn choose_workspace(model: &mut ClientModel, workspace: Workspace) {
    stand(model, workspace);
    act(model, ReaderAct::LandedIn(crate::landing::LandedBy::Choice));
}

/// What the last step's Server answers comes to.
fn answer(
    model: &mut ClientModel,
    answer: Result<ResolvedWorkspace, String>,
) -> Option<Result<ResolvedWorkspace, String>> {
    let surface = WorkspaceResolutionSurface::Landing;
    let asked = model.resolutions().awaited(surface)?;
    let origin = model.landing_origin().clone();
    model
        .take_resolution(&origin, surface, asked, answer)
        .map(|resolved| resolved.result)
}

/// The directory the next step asks the Landing's Server to resolve.
#[track_caller]
fn asks(model: &mut ClientModel) -> PathBuf {
    match model.next_landing_step() {
        Some(LandingStep::Resolve { request, .. }) => request.path,
        other => panic!("its Server is asked, not {other:?}"),
    }
}

#[track_caller]
fn finds(model: &mut ClientModel, workspace: &Workspace) {
    assert_eq!(asks(model), workspace.path);
    let found = answer(model, Ok(resolved(workspace.clone())))
        .expect("the Landing stands there")
        .expect("it is no refusal");
    model.adopt_landing(found);
    assert_eq!(model.landing().workspace().path, workspace.path);
    assert!(!model.landing_is_being_found() && !model.landing_stands_nowhere());
    assert!(model.next_landing_step().is_none(), "it is found once");
}

#[track_caller]
fn finds_nothing(model: &mut ClientModel) {
    assert!(model.next_landing_step().is_none());
    assert!(model.landing_stands_nowhere());
}

#[track_caller]
fn waits(model: &mut ClientModel) {
    assert!(model.next_landing_step().is_none());
    assert!(model.landing_is_being_found());
}

#[test]
fn a_clone_of_what_the_landing_leaves_comes_before_the_last_chosen_and_the_last_worked_in() {
    let mut model = standing_in(cloned("widget", WIDGET));
    choose_machine(&mut model, studio());
    choose_workspace(&mut model, directory("notes"));
    choose_machine(&mut model, Origin::Local);
    choose_workspace(&mut model, cloned("widget", WIDGET));

    choose_machine(&mut model, studio());
    waits(&mut model);
    let first = cloned("first", "https://HOST/acme/widget");
    list(
        &mut model,
        &studio(),
        vec![
            directory("notes"),
            cloned("fork", "https://host/other/widget"),
            first.clone(),
            cloned("second", WIDGET),
        ],
    );
    list_sessions(&mut model, &studio(), vec!["notes"]);
    finds(&mut model, &first);
}

#[test]
fn of_several_clones_the_last_chosen_there_is_the_one() {
    let mut model = standing_in(cloned("widget", WIDGET));
    let second = cloned("second", WIDGET);
    choose_machine(&mut model, studio());
    choose_workspace(&mut model, second.clone());
    choose_machine(&mut model, Origin::Local);
    choose_workspace(&mut model, cloned("widget", WIDGET));

    choose_machine(&mut model, studio());
    list(
        &mut model,
        &studio(),
        vec![cloned("first", WIDGET), second.clone()],
    );
    finds(&mut model, &second);
}

#[test]
fn with_no_clone_there_the_last_chosen_then_the_last_worked_in_then_none() {
    let mut model = standing_in(cloned("widget", WIDGET));
    let (notes, atlas) = (directory("notes"), directory("atlas"));

    choose_machine(&mut model, studio());
    list(&mut model, &studio(), vec![notes.clone(), atlas.clone()]);
    waits(&mut model);
    list_sessions(&mut model, &studio(), vec!["atlas", "notes"]);
    finds(&mut model, &atlas);

    choose_workspace(&mut model, notes.clone());
    choose_machine(&mut model, laptop());
    list(&mut model, &laptop(), Vec::new());
    list_sessions(&mut model, &laptop(), Vec::new());
    finds_nothing(&mut model);

    choose_machine(&mut model, studio());
    finds(&mut model, &notes);
}

#[test]
fn a_landing_leaving_no_url_or_a_local_one_matches_nothing() {
    for left in [directory("widget"), cloned("widget", "/srv/widget.git")] {
        let mut model = standing_in(left);
        choose_machine(&mut model, studio());
        list(
            &mut model,
            &studio(),
            vec![cloned("other", "/srv/widget.git"), directory("atlas")],
        );
        list_sessions(&mut model, &studio(), vec!["atlas"]);
        finds(&mut model, &directory("atlas"));
    }
}

#[test]
fn a_url_read_since_the_landing_stood_there_is_what_it_leaves() {
    let mut model = standing_in(directory("widget"));
    list(&mut model, &Origin::Local, vec![cloned("widget", WIDGET)]);
    choose_machine(&mut model, studio());
    let there = cloned("there", WIDGET);
    list(&mut model, &studio(), vec![there.clone()]);
    finds(&mut model, &there);
}

#[test]
fn coming_back_follows_the_rule_and_not_where_the_landing_last_stood() {
    let mut model = standing_in(directory("launched"));
    let far = cloned("far", WIDGET);
    choose_machine(&mut model, studio());
    choose_workspace(&mut model, far);

    choose_machine(&mut model, Origin::Local);
    let clone = cloned("widget", WIDGET);
    list(
        &mut model,
        &Origin::Local,
        vec![directory("launched"), clone.clone()],
    );
    finds(&mut model, &clone);
}

#[test]
fn passing_through_a_machine_that_has_yet_to_answer_leaves_the_same_repository() {
    let mut model = standing_in(cloned("widget", WIDGET));
    choose_machine(&mut model, studio());
    waits(&mut model);
    choose_machine(&mut model, laptop());
    let there = cloned("there", WIDGET);
    list(&mut model, &laptop(), vec![there.clone()]);
    finds(&mut model, &there);
}

#[test]
fn one_gone_or_refused_is_passed_over_for_the_next() {
    let mut model = standing_in(cloned("widget", WIDGET));
    let (gone, refused, stale, atlas) = (
        Workspace {
            unavailable: Some(WorkspaceUnavailability::Gone),
            ..cloned("gone", WIDGET)
        },
        cloned("refused", WIDGET),
        directory("stale"),
        directory("atlas"),
    );
    choose_machine(&mut model, studio());
    choose_workspace(&mut model, stale.clone());
    choose_machine(&mut model, Origin::Local);
    choose_workspace(&mut model, cloned("widget", WIDGET));

    choose_machine(&mut model, studio());
    list(
        &mut model,
        &studio(),
        vec![gone, refused.clone(), atlas.clone()],
    );
    list_sessions(&mut model, &studio(), vec!["stale", "atlas"]);
    assert_eq!(asks(&mut model), refused.path);
    assert!(answer(&mut model, Err("no".to_owned())).is_none());

    assert_eq!(asks(&mut model), stale.path);
    let mut unavailable = resolved(stale);
    unavailable.execution_status = ExecutionDirectoryStatus::Unavailable {
        reason: "gone".to_owned(),
    };
    // It was worked in here before, so the directory asked for may be what is
    // gone, and it is stood in as the picker would stand it.
    let answered = answer(&mut model, Ok(unavailable));
    assert!(answered.is_some());

    // Never worked in by this Client, it is the Workspace that is gone.
    let mut model = standing_in(directory("widget"));
    choose_machine(&mut model, studio());
    list(&mut model, &studio(), Vec::new());
    list_sessions(&mut model, &studio(), vec!["stale", "atlas"]);
    assert_eq!(asks(&mut model), root().join("stale"));
    let mut unavailable = resolved(directory("stale"));
    unavailable.execution_status = ExecutionDirectoryStatus::Unavailable {
        reason: "gone".to_owned(),
    };
    assert!(answer(&mut model, Ok(unavailable)).is_none());
    finds(&mut model, &atlas);
}

#[test]
fn a_machine_out_of_reach_settles_once_it_answers_whatever_it_said_before() {
    let mut model = standing_in(cloned("widget", WIDGET));
    choose_machine(&mut model, studio());
    let there = cloned("there", WIDGET);
    list(&mut model, &studio(), vec![there.clone()]);
    asks(&mut model);
    // Refused with the connection, before its loss is known.
    assert!(answer(&mut model, Err("lost".to_owned())).is_none());
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    waits(&mut model);
    assert!(!model.landing_server_answers());

    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    finds(&mut model, &there);
}

#[test]
fn nothing_is_begun_until_it_is_found_and_a_choice_meanwhile_wins() {
    let mut model = standing_in(cloned("widget", WIDGET));
    own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::default()));
    choose_machine(&mut model, studio());
    assert!(model.landing_place().held.is_some());
    let there = cloned("there", WIDGET);
    list(&mut model, &studio(), vec![there.clone()]);
    asks(&mut model);

    stand(&mut model, directory("chosen"));
    assert!(model.landing_place().held.is_none());
    assert!(answer(&mut model, Ok(resolved(there))).is_none());
    assert_eq!(model.landing().workspace().path, root().join("chosen"));
    assert!(model.next_landing_step().is_none());
}

#[test]
fn a_remote_withholding_its_directories_is_stood_in_as_it_lists_them() {
    let mut model = standing_in(cloned("widget", WIDGET));
    let mut withholding = paired("studio", &key("studio"));
    withholding.capabilities = Some(vec![
        PeerCapability::SessionsRead,
        PeerCapability::SessionsOperate,
    ]);
    hear_remotes(&mut model, vec![withholding]);
    choose_machine(&mut model, studio());
    waits(&mut model);
    let there = cloned("there", WIDGET);
    list(&mut model, &studio(), vec![there.clone()]);
    let Some(LandingStep::Stand(place)) = model.next_landing_step() else {
        panic!("it is not to be asked");
    };
    assert_eq!(place.workspace.path, there.path);
    model.adopt_landing(*place);
    assert_eq!(
        model.landing().execution_directory(),
        Some(there.path.as_path())
    );
}

#[test]
fn a_remote_letting_nothing_be_read_is_stood_in_only_where_last_chosen() {
    let mut model = standing_in(cloned("widget", WIDGET));
    let mut closed = paired("studio", &key("studio"));
    closed.capabilities = Some(vec![PeerCapability::FilesystemRead]);
    hear_remotes(&mut model, vec![closed]);
    choose_machine(&mut model, studio());
    finds_nothing(&mut model);

    choose_workspace(&mut model, directory("notes"));
    choose_machine(&mut model, Origin::Local);
    choose_machine(&mut model, studio());
    finds(&mut model, &directory("notes"));
}

#[test]
fn a_pairing_ending_sends_the_landing_to_the_last_chosen_here_or_where_it_stood() {
    for chosen in [Some(directory("notes")), None] {
        let mut model = standing_in(cloned("widget", WIDGET));
        if let Some(chosen) = &chosen {
            choose_workspace(&mut model, chosen.clone());
            stand(&mut model, cloned("widget", WIDGET));
        }
        choose_machine(&mut model, studio());
        choose_workspace(&mut model, cloned("there", WIDGET));
        hear_remotes(&mut model, vec![paired("laptop", &key("laptop"))]);
        assert_eq!(*model.landing_origin(), Origin::Local);
        let notice = model.composer_line().map(str::to_owned);
        assert!(notice.is_some(), "it says why");
        finds(
            &mut model,
            &chosen.unwrap_or_else(|| cloned("widget", WIDGET)),
        );
        assert_eq!(model.composer_line(), notice.as_deref());
    }
}

#[test]
fn unpairing_a_remote_forgets_where_the_landing_stood_and_a_rename_does_not() {
    let mut model = standing_in(directory("widget"));
    let remember = |model: &mut ClientModel| {
        choose_machine(model, studio());
        choose_workspace(model, directory("notes"));
        choose_machine(model, Origin::Local);
        stand(model, directory("widget"));
    };
    remember(&mut model);
    hear_remotes(&mut model, vec![paired("atelier", &key("studio"))]);
    choose_machine(&mut model, Origin::Remote("atelier".to_owned()));
    list(
        &mut model,
        &Origin::Remote("atelier".to_owned()),
        Vec::new(),
    );
    finds(&mut model, &directory("notes"));

    // The name alone, on another key, inherits nothing.
    let mut model = standing_in(directory("widget"));
    remember(&mut model);
    hear_remotes(&mut model, Vec::new());
    hear_remotes(&mut model, vec![paired("studio", "another")]);
    choose_machine(&mut model, studio());
    list(&mut model, &studio(), Vec::new());
    list_sessions(&mut model, &studio(), Vec::new());
    finds_nothing(&mut model);
    // Nor does the key itself, paired again.
    hear_remotes(&mut model, Vec::new());
    hear_remotes(&mut model, vec![paired("studio", &key("studio"))]);
    choose_machine(&mut model, studio());
    list(&mut model, &studio(), Vec::new());
    list_sessions(&mut model, &studio(), Vec::new());
    finds_nothing(&mut model);
}

#[test]
fn what_is_remembered_from_before_this_client_opened_is_where_a_machine_is_stood_on() {
    let mut model = standing_in(directory("widget"));
    let mut memory = LandingMemory::default();
    let notes = directory("notes");
    memory.remember(LandingChoice::Workspace(LandingWorkspace {
        machine: LandingMachine::Remote {
            fingerprint: key("studio"),
        },
        workspace_id: notes.id.clone(),
        path: notes.path.clone(),
    }));
    own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::new(memory)));
    choose_machine(&mut model, studio());
    finds(&mut model, &notes);
}

/// A model opening with no directory of its own, paired with `remotes`, told
/// that `machine` was last chosen, called studio then, and `workspaces`.
fn opening(
    remotes: Vec<Remote>,
    machine: LandingMachine,
    workspaces: &[(LandingMachine, &Workspace)],
) -> (ClientModel, bool) {
    let (model, told) = told_opening(remotes, machine, workspaces);
    (model, told.landing_opened_elsewhere)
}

/// [`opening`], with all that being told came to.
fn told_opening(
    remotes: Vec<Remote>,
    machine: LandingMachine,
    workspaces: &[(LandingMachine, &Workspace)],
) -> (ClientModel, Applied) {
    let mut model = model();
    model.open_where_it_was_left();
    hear_remotes(&mut model, vec![paired("studio", &key("studio"))]);
    assert!(model.next_landing_step().is_none(), "it waits to be told");
    let mut memory = LandingMemory::default();
    memory.remember(LandingChoice::Machine(machine));
    for (machine, workspace) in workspaces {
        memory.remember(LandingChoice::Workspace(LandingWorkspace {
            machine: machine.clone(),
            workspace_id: workspace.id.clone(),
            path: workspace.path.clone(),
        }));
    }
    memory.follow_remotes(&[paired("studio", &key("studio"))]);
    memory.follow_remotes(&remotes);
    hear_remotes(&mut model, remotes);
    let told = own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::new(memory)));
    (model, told)
}

fn on_studio() -> LandingMachine {
    LandingMachine::Remote {
        fingerprint: key("studio"),
    }
}

#[track_caller]
fn opens_where_work_was(model: &mut ClientModel) {
    assert!(model.landing().is_opening());
    assert_eq!(*model.landing_origin(), Origin::Local);
    let Some(LandingStep::Recent { request, .. }) = model.next_landing_step() else {
        panic!("this machine's Server says where work was last");
    };
    assert_eq!(request.fallback, root());
}

#[test]
fn a_client_with_no_directory_of_its_own_opens_where_work_was_last() {
    let (mut model, moved) = opening(Vec::new(), LandingMachine::ThisMachine, &[]);
    assert!(!moved);
    opens_where_work_was(&mut model);
    let found = answer(&mut model, Ok(resolved(directory("atlas"))));
    model.adopt_landing(found.expect("it opens there").expect("it is no refusal"));
    assert!(!model.landing().is_opening());

    // Refused, it stands where it would have fallen back to.
    let (mut model, _) = opening(Vec::new(), LandingMachine::ThisMachine, &[]);
    opens_where_work_was(&mut model);
    assert_eq!(
        answer(&mut model, Err("no".to_owned())).map(Result::err),
        Some(Some("no".to_owned()))
    );
    assert_eq!(model.landing().execution_directory(), Some(root()));
    assert!(model.landing_place().held.is_none());
}

#[test]
fn a_client_opens_on_this_machine_in_the_workspace_last_chosen_there_or_where_work_was() {
    let notes = directory("notes");
    let chosen = [(LandingMachine::ThisMachine, &notes)];
    let (mut model, moved) = opening(Vec::new(), LandingMachine::ThisMachine, &chosen);
    assert!(!moved);
    finds(&mut model, &notes);

    // It is gone, which is no error.
    let (mut model, _) = opening(Vec::new(), LandingMachine::ThisMachine, &chosen);
    asks(&mut model);
    assert!(answer(&mut model, Err("gone".to_owned())).is_none());
    opens_where_work_was(&mut model);
    assert_eq!(model.composer_line(), None);
}

#[test]
fn a_client_opens_on_the_remote_last_chosen_whatever_it_is_called_now() {
    let notes = directory("notes");
    let chosen = [(on_studio(), &notes)];
    let (mut model, moved) = opening(
        vec![paired("atelier", &key("studio"))],
        on_studio(),
        &chosen,
    );
    assert!(moved);
    assert_eq!(
        *model.landing_origin(),
        Origin::Remote("atelier".to_owned())
    );
    assert!(model.landing().is_opening());
    finds(&mut model, &notes);

    // Its Workspace gone, or none chosen there, it goes on by the rule.
    let (mut model, _) = opening(vec![paired("studio", &key("studio"))], on_studio(), &chosen);
    asks(&mut model);
    assert!(answer(&mut model, Err("gone".to_owned())).is_none());
    list(&mut model, &studio(), Vec::new());
    list_sessions(&mut model, &studio(), vec!["atlas"]);
    finds(&mut model, &directory("atlas"));
}

#[test]
fn a_client_opens_on_a_remote_out_of_reach_and_stands_there_as_it_answers() {
    let notes = directory("notes");
    let unavailable = Remote {
        status: RemoteStatus::Unavailable,
        ..paired("studio", &key("studio"))
    };
    let (mut model, moved) = opening(vec![unavailable], on_studio(), &[(on_studio(), &notes)]);
    assert!(moved);
    catalog(
        &mut model,
        &studio(),
        ManagedEvent::Recovering(recovering(1)),
    );
    assert_eq!(*model.landing_origin(), studio());
    waits(&mut model);
    catalog(&mut model, &studio(), ManagedEvent::RemoteRecovered);
    finds(&mut model, &notes);
}

#[test]
fn a_remote_last_chosen_that_may_not_be_begun_on_is_named_and_let_go_of_where_its_pairing_ended() {
    let standing = |status| Remote {
        status,
        ..paired("studio", &key("studio"))
    };
    for (remotes, said, ended) in [
        (Vec::new(), "studio was removed from this machine.", true),
        // The name alone is another machine.
        (
            vec![paired("studio", "another")],
            "studio was removed from this machine.",
            true,
        ),
        (
            vec![standing(RemoteStatus::Revoked)],
            "studio removed this machine. Pair again with a fresh invite using `/pair`.",
            true,
        ),
        (
            vec![standing(RemoteStatus::Behind)],
            "studio runs an older Shaman. Update it there to reach it.",
            false,
        ),
        (
            vec![standing(RemoteStatus::Ahead)],
            "Update Shaman on this machine to reach studio.",
            false,
        ),
    ] {
        let notes = directory("notes");
        let (mut model, told) = told_opening(
            remotes,
            on_studio(),
            &[(LandingMachine::ThisMachine, &notes)],
        );
        assert!(!told.landing_opened_elsewhere);
        let here = LandingChoice::Machine(LandingMachine::ThisMachine);
        assert_eq!(
            told.transition,
            if ended {
                ClientTransition::RememberLandingChoice(here)
            } else {
                ClientTransition::Continue
            },
            "{said}"
        );
        assert_eq!(model.composer_line(), Some(said));
        assert_eq!(*model.landing_origin(), Origin::Local);
        finds(&mut model, &notes);
        assert_eq!(model.composer_line(), Some(said), "it is still said");
    }
}

#[test]
fn what_the_reader_does_before_the_client_is_told_stands() {
    let mut model = model();
    model.open_where_it_was_left();
    hear_remotes(
        &mut model,
        ["studio", "laptop"]
            .map(|name| paired(name, &key(name)))
            .to_vec(),
    );
    choose_machine(&mut model, laptop());
    let mut memory = LandingMemory::default();
    memory.remember(LandingChoice::Machine(on_studio()));
    let told = own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::new(memory)));
    assert!(!told.landing_opened_elsewhere);
    assert_eq!(*model.landing_origin(), laptop());
}

#[test]
fn a_client_launched_in_a_directory_opens_on_this_machine_whatever_was_chosen() {
    let mut model = standing_in(directory("launched"));
    let mut memory = LandingMemory::default();
    memory.remember(LandingChoice::Machine(on_studio()));
    let told = own_lifecycle(&mut model, ManagedEvent::LandingMemory(Box::new(memory)));
    assert!(!told.landing_opened_elsewhere);
    assert_eq!(*model.landing_origin(), Origin::Local);
    assert_eq!(model.landing().workspace().path, root().join("launched"));
}

#[test]
fn a_client_launched_in_a_directory_stands_there_while_its_server_reads_it() {
    let mut model = model();
    model.find_where_it_launched();
    assert!(
        !model.landing_is_being_found(),
        "it may begin there already"
    );
    assert_eq!(asks(&mut model), root());
    assert_eq!(model.landing().execution_directory(), Some(root() as &Path));
}

#[test]
fn a_launched_client_coming_back_to_nothing_stands_where_it_was_launched() {
    let launched = root().join("launched");
    let gone = |mut model: ClientModel| {
        choose_machine(&mut model, studio());
        choose_machine(&mut model, Origin::Local);
        list(&mut model, &Origin::Local, Vec::new());
        model
    };
    let mut model = standing_in(Workspace::directory(launched.clone()));
    model.find_where_it_launched();
    stand(&mut model, Workspace::directory(launched.clone()));
    let mut model = gone(model);
    list_sessions(&mut model, &Origin::Local, vec!["notes"]);
    assert_eq!(asks(&mut model), root().join("notes"), "work comes first");
    assert!(answer(&mut model, Err("no".to_owned())).is_none());
    finds(&mut model, &Workspace::directory(launched.clone()));

    let mut model = gone(model);
    list_sessions(&mut model, &Origin::Local, Vec::new());
    assert_eq!(asks(&mut model), launched);
    assert!(answer(&mut model, Err("gone".to_owned())).is_none());
    finds_nothing(&mut model);

    // One with no directory of its own has none to stand in.
    let mut model = gone(standing_in(directory("home")));
    list_sessions(&mut model, &Origin::Local, Vec::new());
    finds_nothing(&mut model);
}

#[test]
fn sessions_that_cannot_be_read_settle_nothing_until_a_later_listing_answers() {
    let mut model = standing_in(directory("home"));
    choose_machine(&mut model, studio());
    list(&mut model, &studio(), Vec::new());
    waits(&mut model);
    let asked = |model: &mut ClientModel| {
        model
            .sidebar_mut()
            .take_listing_requests()
            .into_iter()
            .find(|asked| *asked.origin() == studio())
    };
    model.sidebar_mut().catch_up_origin(studio());
    let request = asked(&mut model).expect("its Sessions may be read");
    model
        .sidebar_mut()
        .fail_listing(&request, "Could not load sessions".to_owned());
    waits(&mut model);
    let why = "Could not load sessions; choose a workspace to start a session";
    assert_eq!(model.composer_line(), Some(why));
    waits(&mut model);
    assert!(asked(&mut model).is_none(), "it is not asked for in a loop");

    list_sessions(&mut model, &studio(), vec!["widget"]);
    assert_eq!(asks(&mut model), root().join("widget"));
    let there = resolved(directory("widget"));
    let there = answer(&mut model, Ok(there)).expect("it stands there");
    model.adopt_landing(there.expect("it stands there"));
    assert_eq!(model.composer_line(), None);
}

#[test]
fn choosing_the_machine_the_landing_stands_on_moves_nothing() {
    let mut model = standing_in(cloned("widget", WIDGET));
    choose_machine(&mut model, Origin::Local);
    assert_eq!(model.landing().workspace().path, root().join("widget"));
    assert!(model.next_landing_step().is_none());
}

#[test]
fn a_remote_that_may_be_read_again_is_looked_through_again() {
    let mut model = standing_in(cloned("widget", WIDGET));
    let mut closed = paired("studio", &key("studio"));
    closed.capabilities = Some(Vec::new());
    hear_remotes(&mut model, vec![closed]);
    choose_machine(&mut model, studio());
    finds_nothing(&mut model);
    let open = Remote {
        status: RemoteStatus::Available,
        ..paired("studio", &key("studio"))
    };
    hear_remotes(&mut model, vec![open]);
    let there = cloned("there", WIDGET);
    list(&mut model, &studio(), vec![there.clone()]);
    finds(&mut model, &there);
}
