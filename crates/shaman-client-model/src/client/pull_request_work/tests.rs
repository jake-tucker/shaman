//! What the model has the work on pull requests done of, and what it says of
//! it outside its sheets, with no Server and no runtime.

use shaman_protocol::{
    CheckoutKind, CheckoutStateChanged, ClientKind, ExecutionDirectory, PromptDelivery,
    PullRequestChecksState, PullRequestState, SessionId, SessionListItem, SessionSnapshot,
    SessionStatus, SessionWorkingChanged, WorkingTreeStatus,
};

use super::*;
use crate::{
    client::{AvailabilityContext, CommandAvailability},
    commands::SemanticCommandId,
    entrance::{ClientTransition, ReaderAct},
    fixtures::{act, model, on_branch, open_on, own_lifecycle, root, studio, submit, write},
    pull_request_work::{
        WorkRequest, WorkResponse,
        tests::{
            NOW, answer, asked, branch_status, is_tree, issue_link, link, look, named, tree, watch,
        },
    },
};

const DIRECTORY: &str = if cfg!(windows) { r"C:\work" } else { "/work" };

/// A Session in the Worktree at the fixtures' root, on its own branch.
fn session() -> SessionSnapshot {
    let mut session = crate::fixtures::snapshot();
    session.title = "Steady the menu".to_owned();
    session.session.checkout =
        Some(on_branch(DIRECTORY, CheckoutKind::Linked, "steady-menu").association);
    session
}

fn linking(pull_requests: Vec<shaman_protocol::SessionPullRequestLink>) -> SessionSnapshot {
    SessionSnapshot {
        linked_pull_requests: pull_requests,
        ..session()
    }
}

/// The row of `session`, as its Server lists it.
fn row(session: &SessionSnapshot) -> SessionListItem {
    SessionListItem::Readable(Box::new(summary(session)))
}

fn summary(session: &SessionSnapshot) -> SessionSummary {
    SessionSummary {
        linked_issues: session.linked_issues.clone(),
        linked_pull_requests: session.linked_pull_requests.clone(),
        checkout_state: None,
        session: session.session.clone(),
        title: session.title.clone(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        created_at: NOW,
        updated_at: NOW,
    }
}

fn working(mut session: SessionSnapshot, title: &str) -> SessionSnapshot {
    session.title = title.to_owned();
    session.session.id = SessionId::new();
    session.session.status = SessionStatus::Active;
    session.session.working_since = Some(NOW);
    session
}

fn list(model: &mut ClientModel, rows: Vec<SessionListItem>) {
    model.sidebar_mut().ask_for_sessions();
    let requests = model.sidebar_mut().take_listing_requests();
    model.sidebar_mut().load(&requests[0], rows);
}

fn available(model: &ClientModel, id: SemanticCommandId) -> Result<(), String> {
    let context = AvailabilityContext {
        client: ClientKind::Tui,
        ..AvailabilityContext::for_desktop()
    };
    match model.command_availability(id, &context) {
        CommandAvailability::Available => Ok(()),
        CommandAvailability::Unavailable(reason) => Err(reason),
    }
}

/// Answers how the Worktree the reader stands in stands.
fn stands(model: &mut ClientModel, status: WorkingTreeStatus) {
    model.settle_work(NOW);
    let ask = asked(model.work_mut(), is_tree);
    answer(
        model.work_mut(),
        &ask,
        WorkResponse::WorkingTree(Box::new(status)),
    );
}

#[test]
fn a_header_says_the_one_pull_request_a_session_is_told_by_and_how_many_more_it_links() {
    let mut merged = link(150);
    merged.snapshot.as_mut().unwrap().state = PullRequestState::Merged;
    let mut session = linking(vec![link(142), merged]);
    session.linked_issues = vec![issue_link()];
    let pill = |session: &SessionSnapshot| open_on(session).links_pill();
    let Some(LinksPill::PullRequest {
        number,
        look,
        watch: watched,
        more,
        ..
    }) = pill(&session)
    else {
        panic!("it links pull requests");
    };
    assert_eq!(
        (number, look, watched, more),
        (142, PullRequestLook::Open, None, 2),
        "an open one before one merged since"
    );

    session.linked_pull_requests[1].watch = Some(watch(PullRequestWatchUntil::Merged, true));
    let Some(LinksPill::PullRequest { number, watch, .. }) = pill(&session) else {
        panic!("it links pull requests");
    };
    assert_eq!(
        (number, watch),
        (150, Some((PullRequestWatchUntil::Merged, true))),
        "one that holds it monitoring before any"
    );

    session.linked_pull_requests.clear();
    assert_eq!(
        pill(&session),
        Some(LinksPill::Issue {
            key: "#7".to_owned(),
            more: 0
        })
    );
    session.linked_issues.clear();
    assert_eq!(pill(&session), None);
}

#[test]
fn a_subagents_session_links_nothing_and_says_whose_does() {
    let mut session = linking(vec![link(142)]);
    session.session.parent = Some(SessionId::new());
    let mut model = open_on(&session);
    assert_eq!(model.links_pill(), None);
    let refusal = available(&model, SemanticCommandId::LinksToggle).unwrap_err();
    assert_eq!(
        refusal,
        "A subagent's session links nothing — its top-level session does"
    );
    model.open_links_sheet();
    assert!(!model.work().is_open());
    assert_eq!(model.composer_line(), Some(refusal.as_str()));
}

#[test]
fn what_cannot_be_done_from_here_is_refused_by_why() {
    let landing = model();
    for id in [
        SemanticCommandId::LinksToggle,
        SemanticCommandId::Watch,
        SemanticCommandId::PullRequestUnwatch,
    ] {
        assert_eq!(
            available(&landing, id).unwrap_err(),
            "Open a session to see what it links"
        );
    }
    let mut outside = session();
    outside.session.checkout = None;
    let outside = open_on(&outside);
    for id in [
        SemanticCommandId::GitActionsToggle,
        SemanticCommandId::GitCommit,
        SemanticCommandId::GitPush,
        SemanticCommandId::GitPullRequest,
        SemanticCommandId::GitCommitPush,
        SemanticCommandId::GitCommitPushPullRequest,
        SemanticCommandId::PullRequestCheckout,
    ] {
        assert_eq!(
            available(&landing, id).unwrap_err(),
            "There's no Git repository here to act on"
        );
        assert!(available(&outside, id).is_err());
        assert_eq!(available(&open_on(&session()), id), Ok(()));
    }
    assert_eq!(available(&outside, SemanticCommandId::LinksToggle), Ok(()));
    assert_eq!(outside.git_pill(), None);
}

#[test]
fn a_header_offers_what_the_branch_wants_and_then_what_is_done_of_it() {
    let mut model = open_on(&session());
    assert_eq!(model.git_pill(), Some(GitPill::Offer(None)));
    stands(&mut model, tree(&["menu.rs"]));
    let offered = model.git_pill().expect("it is in a worktree");
    assert_eq!(
        offered,
        GitPill::Offer(Some(GitStackedAction::CommitPushPr))
    );
    assert_eq!(offered.label(), "Commit, push & PR");
    // Its pull request heard of since, there is none left to open.
    let status = branch_status(Some(PullRequestState::Open), NOW.0);
    own_lifecycle(&mut model, ManagedEvent::BranchPullRequestChanged(status));
    assert_eq!(
        model.git_pill(),
        Some(GitPill::Offer(Some(GitStackedAction::CommitPush)))
    );

    model.open_git_actions(Some(GitStackedAction::Push));
    stands(&mut model, tree(&["menu.rs"]));
    look(model.work_mut());
    model.work_mut().activate_actions();
    let begin = asked(model.work_mut(), |request| {
        matches!(request, WorkRequest::BeginAction(_))
    });
    let WorkRequest::BeginAction(request) = &begin.request else {
        unreachable!();
    };
    assert_eq!(request.action, GitStackedAction::Push);
    assert_eq!(model.git_pill().map(|pill| pill.label()), Some("Push"));
}

#[test]
fn a_session_at_work_holds_back_a_commit_by_what_is_open_of_it_over_what_is_listed() {
    let busy = |model: &mut ClientModel| {
        model.open_git_actions(Some(GitStackedAction::Commit));
        model.settle_work(NOW);
        model
            .work()
            .actions_reading()
            .expect("it is open")
            .refusal
            .clone()
    };
    let held = |title: &str| {
        Some(format!(
            "“{title}” is working in this worktree — wait for it to finish, or choose Push or \
             Create PR"
        ))
    };
    let open = session();
    let mut at_work = open.clone();
    at_work.session.status = SessionStatus::Active;
    at_work.session.working_since = Some(NOW);

    let mut model = open_on(&at_work);
    stands(&mut model, tree(&["menu.rs"]));
    assert_eq!(busy(&mut model), held("Steady the menu"));

    // Its row was read while it worked, and it has stopped since.
    let mut model = open_on(&open);
    stands(&mut model, tree(&["menu.rs"]));
    list(&mut model, vec![row(&at_work)]);
    assert_eq!(busy(&mut model), None);

    // Another works in the same Worktree, and one more in another.
    let mut elsewhere = working(open.clone(), "Elsewhere");
    elsewhere.session.checkout =
        Some(on_branch("elsewhere", CheckoutKind::Linked, "other").association);
    list(
        &mut model,
        vec![row(&working(open, "Redraw the bar")), row(&elsewhere)],
    );
    assert_eq!(busy(&mut model), held("Redraw the bar"));
}

#[test]
fn a_worktree_is_read_again_as_its_session_stops_working_or_its_branch_moves() {
    let open = session();
    let mut model = open_on(&open);
    stands(&mut model, tree(&[]));
    model.settle_work(NOW);
    model.take_work_asks();

    own_lifecycle(
        &mut model,
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id: open.session.id,
            working_since: None,
        }),
    );
    stands(&mut model, tree(&["menu.rs"]));

    let moved = on_branch(DIRECTORY, CheckoutKind::Linked, "another");
    own_lifecycle(
        &mut model,
        ManagedEvent::CheckoutStateChanged(CheckoutStateChanged {
            checkout_id: moved.association.id.clone(),
            checkout_state: Some(moved),
        }),
    );
    asked(model.work_mut(), is_tree);
}

#[test]
fn the_sheets_are_put_away_as_their_reader_turns_from_what_they_are_of() {
    let mut model = open_on(&linking(vec![link(142)]));
    model.open_links_sheet();
    model.settle_work(NOW);
    assert!(model.work().is_open() && model.shown_links().is_some());
    crate::fixtures::open_landing(&mut model);
    model.settle_work(NOW);
    assert!(!model.work().is_open());

    let mut model = open_on(&session());
    model.open_git_actions(None);
    model.settle_work(NOW);
    assert!(model.work().is_open());
    crate::fixtures::open_landing(&mut model);
    model.settle_work(NOW);
    assert!(!model.work().is_open());
}

#[test]
fn a_command_watches_the_pull_request_a_session_is_told_by_or_its_branchs() {
    let watched = |model: &mut ClientModel| {
        let ask = asked(model.work_mut(), |request| {
            matches!(request, WorkRequest::Watch { .. })
        });
        let WorkRequest::Watch { request, .. } = ask.request else {
            unreachable!();
        };
        (request.pull_request, request.until)
    };
    let mut model = open_on(&linking(vec![link(142), link(9)]));
    assert!(model.watch_pull_request(None));
    assert_eq!(
        watched(&mut model),
        (named(142), Some(PullRequestWatchUntil::Checks))
    );
    let mut model = open_on(&linking(vec![link(142)]));
    assert!(model.watch_pull_request(Some(" Merged ")));
    assert_eq!(
        watched(&mut model),
        (named(142), Some(PullRequestWatchUntil::Merged))
    );

    let mut model = open_on(&session());
    assert!(!model.watch_pull_request(Some("lunch")));
    assert_eq!(
        model.composer_line(),
        Some("Use /watch checks, /watch merged or /watch <run URL>")
    );
    assert!(!model.watch_pull_request(None));
    assert!(
        model
            .composer_line()
            .is_some_and(|line| line.starts_with("No pull request is linked to watch"))
    );
    // Its branch has one, which is linked as it is watched.
    stands(&mut model, tree(&[]));
    let status = branch_status(Some(PullRequestState::Open), NOW.0);
    own_lifecycle(&mut model, ManagedEvent::BranchPullRequestChanged(status));
    assert!(model.watch_pull_request(None));
    assert_eq!(watched(&mut model).0, named(142));
}

#[test]
fn a_command_watches_no_more_the_one_watched_and_asks_which_of_several() {
    let held = |number| {
        let mut link = link(number);
        link.watch = Some(watch(PullRequestWatchUntil::Checks, true));
        link
    };
    let is_unwatch = |request: &WorkRequest| matches!(request, WorkRequest::Unwatch { .. });
    let mut model = open_on(&linking(vec![link(142)]));
    assert!(!model.unwatch_pull_request());
    assert_eq!(
        model.composer_line(),
        Some("This session watches no pull request")
    );
    let mut model = open_on(&linking(vec![link(142), held(9)]));
    assert!(model.unwatch_pull_request());
    let ask = asked(model.work_mut(), is_unwatch);
    assert!(matches!(&ask.request, WorkRequest::Unwatch { request, .. }
        if request.pull_request == named(9)));
    let mut model = open_on(&linking(vec![held(142), held(9)]));
    assert!(model.unwatch_pull_request());
    assert!(
        !model
            .take_work_asks()
            .iter()
            .any(|ask| is_unwatch(&ask.request))
    );
    assert!(model.shown_links().is_some(), "its reader says which");
}

#[test]
fn a_row_says_its_pull_request_or_else_what_nobody_else_has() {
    let mut model = open_on(&session());
    let unlinked = summary(&session());
    assert_eq!(model.row_badge(&Outlook::Local, &unlinked), None);
    let ahead = WorkingTreeStatus {
        ahead_count: 3,
        ..tree(&[])
    };
    stands(&mut model, ahead);
    assert_eq!(
        model.row_badge(&Outlook::Local, &unlinked),
        Some(RowBadge::Unpushed(3))
    );
    assert_eq!(
        model.row_badge(&studio(), &unlinked),
        None,
        "the same worktree on another machine is another"
    );
    let mut running = link(142);
    running.snapshot.as_mut().unwrap().checks_state = PullRequestChecksState::Pending;
    running.watch = Some(watch(PullRequestWatchUntil::Checks, true));
    assert_eq!(
        model.row_badge(&Outlook::Local, &summary(&linking(vec![running.clone()]))),
        Some(RowBadge::PullRequest {
            number: 142,
            look: PullRequestLook::Open,
            checks: Some(("checks running", StatusRole::Warning)),
            watch: Some((PullRequestWatchUntil::Checks, true)),
        })
    );
    running.snapshot.as_mut().unwrap().state = PullRequestState::Merged;
    running.watch = None;
    assert_eq!(
        model.row_badge(&Outlook::Local, &summary(&linking(vec![running.clone()]))),
        Some(RowBadge::PullRequest {
            number: 142,
            look: PullRequestLook::Merged,
            checks: None,
            watch: None,
        }),
        "the checks of one merged matter no more"
    );
    let listed = RowPullRequest::listed(&summary(&linking(vec![running]))).expect("it links one");
    assert_eq!(
        (listed.number, listed.title.as_str(), listed.watch.as_str()),
        (142, "Steady the menu", "Not watched")
    );
    assert_eq!(RowPullRequest::listed(&unlinked), None);
    assert_eq!(model.open_row_pull_request(), None);
    let mut held = link(142);
    held.watch = Some(watch(PullRequestWatchUntil::Checks, true));
    let card = open_on(&linking(vec![held]))
        .open_row_pull_request()
        .expect("it links one");
    assert_eq!((card.number, card.holding), (142, true));
    assert_eq!(card.title, "Steady the menu");
    assert_eq!(card.watch, "Watching · holding (until: checks)");
}

// ---- What a Landing begins from ----

fn start(title: &str) -> StartFromPullRequest {
    let mut link = link(142);
    link.snapshot.as_mut().unwrap().title = title.to_owned();
    StartFromPullRequest {
        origin: Outlook::Local,
        directory: ExecutionDirectory {
            path: root().join("pr-142"),
        },
        link,
        note: None,
    }
}

fn from_issue() -> crate::issues::StartFromIssue {
    crate::issues::StartFromIssue {
        origin: Outlook::Local,
        link: shaman_protocol::IssueLinkRequest {
            issue: issue_link().issue,
            display_key: Some("#7".to_owned()),
            title: Some("The menu wobbles".to_owned()),
            url: None,
        },
        workspace: None,
    }
}

fn with_an_agent() -> ClientModel {
    let mut model = model();
    act(
        &mut model,
        ReaderAct::ChooseAgentSelection(shaman_protocol::AgentSelection {
            provider: shaman_protocol::ProviderId::new("codex"),
            model: shaman_protocol::ModelId::new("gpt"),
            options: Vec::new(),
        }),
    );
    model
}

fn created(model: &mut ClientModel) -> Box<shaman_protocol::CreateSessionRequest> {
    let ClientTransition::CreateSession { request, .. } =
        submit(model, PromptDelivery::Steer).transition
    else {
        panic!("a session is asked for")
    };
    request.into()
}

#[test]
fn a_session_begins_from_a_pull_request_by_the_very_words_the_landing_shows() {
    for title in [
        "Steady the menu".to_owned(),
        "Steady\u{1b} the\n\u{202e}menu\u{200b}".to_owned(),
        "Long ".repeat(80),
        String::new(),
    ] {
        let mut model = with_an_agent();
        let start = start(&title);
        model.begin_from_pull_request(&start);
        let shown = model.landing().pull_request().expect("it is attached");
        assert_eq!(shown.look, PullRequestLook::Open);
        let request = created(&mut model);
        assert_eq!(
            request.prompt.text,
            format!("Work on PR #{}: {}", shown.number, shown.title).trim_end_matches(": "),
            "of {title:?}"
        );
        assert_eq!(request.linked_pull_requests, [start.link]);
    }
}

#[test]
fn a_pull_request_checked_out_is_attached_and_says_where_to_land() {
    let mut model = open_on(&session());
    let mut start = start("Steady the menu");
    start.origin = studio();
    let land = model.begin_from_pull_request(&start);
    assert_eq!(land.origin, studio());
    assert_eq!(land.request.path, root().join("pr-142"));
    assert_eq!(land.workspace, session().session.workspace);
    // Turning there and opening the Landing leave it attached.
    act(&mut model, ReaderAct::TurnOutlook(studio()));
    crate::fixtures::open_landing(&mut model);
    assert_eq!(
        model.landing().pull_request().map(|it| it.number),
        Some(142)
    );
}

#[test]
fn what_another_session_came_to_is_said_by_its_name() {
    let one = linking(vec![link(142)]);
    let mut model = open_on(&one);
    list(&mut model, vec![row(&one)]);
    assert!(model.watch_pull_request(None));
    let ask = asked(model.work_mut(), |request| {
        matches!(request, WorkRequest::Watch { .. })
    });
    crate::fixtures::open_landing(&mut model);
    model.take_work_answer(WorkAnswer {
        id: ask.id,
        result: Ok(WorkResponse::Watched(Box::default())),
    });
    model.settle_work(NOW);
    assert_eq!(
        model.composer_line(),
        Some("“Steady the menu”: Watching #142 until its checks finish")
    );
}

#[test]
fn words_written_stand_over_the_pull_requests_own_and_an_issue_is_worked_on_with_it() {
    let mut model = with_an_agent();
    model.begin_from_issue(&from_issue());
    model.begin_from_pull_request(&start("Steady the menu"));
    assert_eq!(
        model.landing().beginning_prompt().as_deref(),
        Some("Work on PR #142: Steady the menu, for #7: The menu wobbles")
    );
    assert!(
        model.landing().new_worktree().is_none(),
        "it is checked out where it begins already"
    );
    write(&mut model, "Only the top one");
    let request = created(&mut model);
    assert_eq!(request.prompt.text, "Only the top one");
    assert_eq!(request.linked_pull_requests.len(), 1);
    assert_eq!(request.linked_issues.len(), 1);
}

#[test]
fn a_pull_request_taken_off_the_landing_is_linked_to_nothing() {
    let mut model = with_an_agent();
    model.begin_from_pull_request(&start("Steady the menu"));
    assert!(model.landing().has_beginning());
    model.landing_mut().detach_pull_request();
    assert!(!model.landing().has_beginning());
    assert!(matches!(
        submit(&mut model, PromptDelivery::Steer).transition,
        ClientTransition::Continue
    ));
    write(&mut model, "Something else");
    assert!(created(&mut model).linked_pull_requests.is_empty());
}

#[test]
fn a_session_refused_is_asked_for_again_with_its_pull_request_and_one_made_spends_it() {
    let mut model = with_an_agent();
    model.begin_from_pull_request(&start("Steady the menu"));
    let refused = created(&mut model);
    let attempt = model.current_creation_attempt().unwrap();
    crate::fixtures::apply(
        &mut model,
        crate::entrance::ClientEvent::SessionCreationFailed {
            attempt,
            prompt_id: refused.prompt.id,
            code: None,
            error: "no".to_owned(),
        },
    );
    let request = created(&mut model);
    assert_eq!(request.linked_pull_requests, refused.linked_pull_requests);
    model.take_created_session(&crate::landing::tests::session_of(&request.prompt));
    assert!(model.landing().pull_request().is_none());

    // One walked away from keeps what was attached since.
    let mut model = with_an_agent();
    model.begin_from_pull_request(&start("First"));
    let first = created(&mut model);
    crate::fixtures::open_landing(&mut model);
    model.begin_from_pull_request(&start("Second"));
    model.take_created_session(&crate::landing::tests::session_of(&first.prompt));
    assert_eq!(
        model
            .landing()
            .pull_request()
            .map(|pull_request| pull_request.title),
        Some("Second".to_owned())
    );
}

#[test]
fn watching_a_run_needs_no_link_and_keeps_the_url_case() {
    let session = session();
    let mut client = open_on(&session);
    let url = "https://github.com/Acme/Widgets/actions/runs/257";
    assert!(client.watch_from_command(Some(url)));
    let requests = client.work_mut().take_asks();
    assert!(requests.iter().any(|ask| matches!(
        &ask.request,
        WorkRequest::WatchWorkflowRun { session_id, request }
        if *session_id == session.session.id && request.url == url
    )));
}

#[test]
fn the_watches_sheet_opens_a_run_and_stops_only_the_selected_watch() {
    use shaman_protocol::{ServerWatchSummary, SessionWatches, WatchKind};
    let mut client = open_on(&session());
    client.open_watches();
    let work = client.work_mut();
    let listing = asked(work, |request| {
        matches!(request, WorkRequest::SessionWatches { .. })
    });
    let run = "https://github.com/acme/widgets/actions/runs/25";
    let row = |id: &str, kind, url: &str| ServerWatchSummary {
        id: id.to_owned(),
        kind,
        url: Some(url.to_owned()),
        started_at: NOW,
        description: "Deploy".to_owned(),
        status: "Waiting".to_owned(),
    };
    answer(
        work,
        &listing,
        WorkResponse::SessionWatches(SessionWatches {
            watches: vec![
                row("p", WatchKind::PullRequest, "file:///tmp/foo"),
                row("w", WatchKind::WorkflowRun, run),
            ],
            detail: None,
        }),
    );
    assert_eq!(work.open_selected_watch(), WorkOutcome::Nothing);
    work.move_watch_focus(1);
    assert_eq!(
        work.open_selected_watch(),
        WorkOutcome::OpenLink(run.to_owned())
    );
    work.stop_selected_watch();
    work.stop_selected_watch();
    let stop = asked(work, |request| {
        matches!(request, WorkRequest::StopServerWatch { .. })
    });
    assert!(matches!(stop.request, WorkRequest::StopServerWatch{request,..} if request.id == "w"));
}

#[test]
fn reference_suggestions_follow_the_latest_token_on_landing_and_in_session() {
    use shaman_protocol::{ComposerReference, ReferenceSearchResults};
    let target = ComposerReference {
        host: "github.com".into(),
        repository: "acme/app".into(),
        number: 42,
        pull_request: false,
        url: "https://github.com/acme/app/issues/42".into(),
        title: None,
        state: None,
    };
    for mut client in [model(), open_on(&session())] {
        let ask = |client: &mut ClientModel, token: &str| {
            assert!(client.reference_completions(token).is_empty());
            client
                .take_work_asks()
                .into_iter()
                .find_map(|ask| match ask.request {
                    WorkRequest::References(search) if search.token == token => Some(ask.id),
                    _ => None,
                })
                .expect("the new token is looked up")
        };
        let first = ask(&mut client, "#4");
        let last = ask(&mut client, "#42");
        let reply = |id, entries| WorkAnswer {
            id,
            result: Ok(WorkResponse::References(ReferenceSearchResults {
                host: "github.com".into(),
                repository: "acme/app".into(),
                entries,
            })),
        };
        client.take_work_answer(reply(last, vec![target.clone()]));
        client.take_work_answer(reply(first, vec![]));
        assert_eq!(client.reference_completions("#42"), vec![target.clone()]);
        assert_eq!(client.reference_label(&target), "#42");
        assert_eq!(
            client.reference_labeler()(&ComposerReference {
                repository: "other/app".into(),
                ..target.clone()
            }),
            "other/app#42"
        );
        let empty = ask(&mut client, "#missing");
        client.take_work_answer(reply(empty, vec![]));
        assert!(client.reference_completions("#missing").is_empty());
        let failed = ask(&mut client, "#error");
        client.take_work_answer(WorkAnswer {
            id: failed,
            result: Err(Default::default()),
        });
        assert!(client.reference_completions("#error").is_empty());
        assert!(client.take_work_asks().is_empty());
    }
}

#[test]
fn watch_uses_references_only_when_unambiguous_and_no_branch_or_deliberate_link_wins() {
    let referenced = |n| SessionPullRequestLink {
        source: shaman_protocol::PullRequestLinkSource::Referenced,
        ..link(n)
    };
    let watched = |mut client: ClientModel| {
        assert!(client.watch_pull_request(None));
        client
            .take_work_asks()
            .into_iter()
            .find_map(|ask| match ask.request {
                WorkRequest::Watch { request, .. } => Some(request.pull_request.number),
                _ => None,
            })
            .unwrap()
    };
    let client = open_on(&linking(vec![link(9), referenced(123)]));
    assert!(matches!(
        client.links_pill(),
        Some(LinksPill::PullRequest { number: 9, .. })
    ));
    assert_eq!(watched(client), 9);
    let mut client = open_on(&linking(vec![referenced(123)]));
    stands(&mut client, tree(&[]));
    own_lifecycle(
        &mut client,
        ManagedEvent::BranchPullRequestChanged(branch_status(Some(PullRequestState::Open), NOW.0)),
    );
    assert_eq!(watched(client), 142);
    assert_eq!(watched(open_on(&linking(vec![referenced(123)]))), 123);
    let mut client = open_on(&linking(vec![referenced(123), referenced(124)]));
    assert!(!client.watch_pull_request(None));
    assert!(client.composer_line().unwrap().contains("/links"));
}
