//! How the listing reads what each Remote answered: the merge, the order,
//! the split into the active and the shelf, and every word and glyph a row
//! carries. A real Serving Server is read in `shaman-served-tests`'s `tests/thin_client/listing.rs`.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use shaman_protocol::{
    ApprovalId, CheckoutAssociation, CheckoutId, CheckoutKind, CheckoutRevision, CheckoutSummary,
    LatestTurnStatus, PostureCeiling, QuestionnaireId, RepositoryId, Session, SessionListItem,
    SessionStanding, SessionSummary, SessionTimestamp, SourceControlAvailability, TurnStatus,
    UnreadableSessionSummary, Waiting, Workspace, WorkspaceId, WorkspacePaths,
};

use super::*;

const DAY: u64 = 24 * 60 * 60 * 1_000;

/// The moment the tests read the listing at: long enough after the epoch
/// for every Session they make to have moved days before it.
const NOW: SessionTimestamp = SessionTimestamp(100 * DAY);

fn root() -> PathBuf {
    Path::new(if cfg!(windows) { r"C:\" } else { "/" }).to_owned()
}

/// A readable Session in the Workspace `workspace`, begun at `created` and
/// last moved at `moved`.
pub(crate) fn session(title: &str, workspace: &str, created: u64, moved: u64) -> SessionSummary {
    SessionSummary {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        checkout_state: None,
        session: Session::for_tests(Workspace::directory(root().join("work").join(workspace))),
        title: title.to_owned(),
        title_pending: false,
        icon: None,
        settled_at: None,
        standing_inputs: Default::default(),
        total_usage: None,
        own_cost: None,
        created_at: SessionTimestamp(created),
        updated_at: SessionTimestamp(moved),
    }
}

pub(crate) fn listed_summary(summary: SessionSummary) -> SessionListItem {
    listed(summary)
}

fn listed(summary: SessionSummary) -> SessionListItem {
    SessionListItem::Readable(Box::new(summary))
}

/// A Session that moved an hour before [`NOW`], begun `created` before it.
fn recent(title: &str, created: u64) -> SessionSummary {
    session(title, "shaman", NOW.0 - created, NOW.0 - 60 * 60 * 1_000)
}

pub(crate) fn remote(name: &str, sessions: Vec<SessionSummary>) -> Answered {
    Answered {
        name: name.to_owned(),
        fingerprint: format!("{name}-key"),
        grant: None,
        refused: None,
        paths: WorkspacePaths::default(),
        paths_heard: false,
        checkouts: Vec::new(),
        sessions: Some(sessions.into_iter().map(listed).collect()),
        workspace_revision: None,
        workspaces: None,
        unreached: None,
        behind: None,
        local_only: false,
        local_network_denied: false,
        relay_hint: None,
        agent: None,
        providers: crate::providers::UNCATALOGUED.clone(),
        resolved: Vec::new(),
    }
}

fn expanded() -> Shelf {
    let mut shelf = Shelf::default();
    shelf.state.toggle();
    shelf
}

fn read(remotes: &[Answered]) -> Listing {
    narrowed(remotes, &Narrowing::default())
}

fn narrowed(remotes: &[Answered], narrowing: &Narrowing) -> Listing {
    present(remotes, NOW, &expanded(), SETTLE_AFTER, narrowing).0
}

fn titles(rows: &[ActiveRow]) -> Vec<&str> {
    rows.iter().map(|row| row.title.as_str()).collect()
}

fn shelved(rows: &[SettledRow]) -> Vec<&str> {
    rows.iter().map(|row| row.title.as_str()).collect()
}

#[test]
fn every_remotes_sessions_merge_into_one_list_most_recently_begun_first() {
    let listing = read(&[
        remote("desk", vec![recent("Oldest", 30), recent("Newest", 10)]),
        remote("lab", vec![recent("Between", 20)]),
    ]);
    assert_eq!(titles(&listing.active), ["Newest", "Between", "Oldest"]);
    assert_eq!(listing.active[0].place, "desk · shaman");
    assert_eq!(listing.active[1].place, "lab · shaman");
    assert_eq!(listing.empty, None);
    assert_eq!(listing.title, "All workspaces");
}

#[test]
fn a_phone_holding_one_remote_names_no_origin() {
    let listing = read(&[remote("desk", vec![recent("Alone", 10)])]);
    assert_eq!(listing.active[0].place, "shaman");
    assert_eq!(listing.title, "All workspaces");
}

#[test]
fn a_row_is_known_by_its_origins_key_and_its_identity_there() {
    let desk = remote("desk", vec![recent("Mine", 10)]);
    let id = desk.sessions.as_ref().unwrap()[0].id();
    let listing = read(&[desk]);
    let reference = &listing.active[0].session;
    assert_eq!(reference, &format!("desk-key/{id}"));
    assert_eq!(referenced(reference), Some(("desk-key", id)));
    assert_eq!(referenced("desk-key"), None);
    assert_eq!(referenced("desk-key/not-an-id"), None);
}

#[test]
fn a_session_settles_when_set_aside_or_after_three_idle_days() {
    let mut set_aside = recent("Set aside", 10);
    set_aside.settled_at = Some(SessionTimestamp(NOW.0 - 5));
    let left = session("Left alone", "shaman", 0, NOW.0 - 3 * DAY);
    let nearly = session("Nearly left alone", "shaman", 2, NOW.0 - 3 * DAY + 1);
    let mut working = session("Working for days", "shaman", 1, NOW.0 - 9 * DAY);
    working.session.working_since = Some(SessionTimestamp(NOW.0 - 9 * DAY));
    let never_moved = session("Never moved", "shaman", NOW.0 - 9 * DAY, NOW.0 - 9 * DAY);

    let (listing, next) = present(
        &[remote(
            "desk",
            vec![set_aside, left, nearly, working, never_moved],
        )],
        NOW,
        &expanded(),
        SETTLE_AFTER,
        &Narrowing::default(),
    );
    assert_eq!(
        titles(&listing.active),
        ["Never moved", "Nearly left alone", "Working for days"]
    );
    assert_eq!(shelved(&listing.settled), ["Set aside", "Left alone"]);
    assert_eq!(listing.settled_heading.as_ref().unwrap().title, "Settled");
    assert_eq!(
        next,
        Some(SessionTimestamp(NOW.0 + 1)),
        "the listing is made again when the next one settles"
    );
}

#[test]
fn the_shelf_stands_most_recently_ended_first_as_slim_rows() {
    let mut early = session("Ended early", "shaman", 0, NOW.0 - 10 * DAY);
    early.settled_at = Some(SessionTimestamp(NOW.0 - 2 * DAY));
    let mut late = session("Ended late", "shaman", 0, NOW.0 - 20 * DAY);
    late.settled_at = Some(SessionTimestamp(NOW.0 - DAY));
    late.icon = Some("md-robot".to_owned());
    let idle = session("Idle", "shaman", 0, NOW.0 - 4 * DAY);

    let listing = read(&[remote("desk", vec![early, idle, late])]);
    assert_eq!(
        shelved(&listing.settled),
        ["Ended late", "Ended early", "Idle"]
    );
    let row = &listing.settled[0];
    assert_eq!(row.ended, instant(SessionTimestamp(NOW.0 - DAY)));
    assert_eq!(row.glyph.as_deref(), Some("\u{f06a9}"));
    assert_eq!(row.unsettle.as_deref(), Some("Unsettle"));
    assert_eq!(
        listing.settled[2].ended,
        instant(SessionTimestamp(NOW.0 - 4 * DAY)),
        "one left alone ended when it last moved"
    );
}

#[test]
fn the_shelf_opens_on_its_first_rows_and_shows_more_a_batch_at_a_time() {
    let settled = (0..37)
        .map(|index| {
            let mut settled = session(&format!("Settled {index}"), "shaman", 0, index);
            settled.settled_at = Some(SessionTimestamp(NOW.0 - index));
            settled
        })
        .collect::<Vec<_>>();
    let desk = [remote("desk", settled)];

    let mut shelf = Shelf::default();
    let read = |shelf: &Shelf| present(&desk, NOW, shelf, SETTLE_AFTER, &Narrowing::default()).0;
    let closed = read(&shelf);
    let heading = closed.settled_heading.as_ref().unwrap();
    assert_eq!(heading.count, "37");
    assert_eq!(heading.label, "Settled, 37");
    assert_eq!(heading.value, "Collapsed");
    assert!(!heading.expanded);
    assert!(closed.settled.is_empty());
    assert_eq!(closed.show_more, None);
    shelf.state.toggle();
    let opened = read(&shelf);
    assert_eq!(opened.settled.len(), 10);
    assert_eq!(opened.settled[0].title, "Settled 0");
    assert_eq!(opened.show_more.as_deref(), Some("Show 25 more"));

    shelf.state.show_more();
    let more = read(&shelf);
    assert_eq!(more.settled.len(), 35);
    assert_eq!(more.show_more.as_deref(), Some("Show 2 more"));

    shelf.state.show_more();
    let whole = read(&shelf);
    assert_eq!(whole.settled.len(), 37);
    assert_eq!(whole.show_more, None);
}

#[test]
fn the_right_slot_reads_the_standing_and_otherwise_when_the_session_last_moved() {
    let since = SessionTimestamp(NOW.0 - 252_000);
    let moved = SessionTimestamp(NOW.0 - 60 * 60 * 1_000);
    let mut working = recent("Working", 1);
    working.session.working_since = Some(since);
    let mut monitoring = recent("Monitoring", 2);
    monitoring.session.monitoring_since = Some(since);
    let mut approving = recent("Approving", 3);
    approving.standing_inputs.pending_approvals = vec![ApprovalId::new(), ApprovalId::new()];
    let mut asking = recent("Asking", 3);
    asking.standing_inputs.pending_questionnaires = vec![QuestionnaireId::new()];
    let mut both = recent("Both", 3);
    both.standing_inputs.pending_approvals = vec![ApprovalId::new()];
    both.standing_inputs.pending_questionnaires = vec![QuestionnaireId::new()];
    let mut failed = recent("Failed", 4);
    failed.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Failed,
        settled_at: Some(moved),
    });
    let mut done = recent("Done", 5);
    done.standing_inputs.latest_turn = Some(LatestTurnStatus {
        status: TurnStatus::Completed,
        settled_at: Some(moved),
    });
    let quiet = recent("Quiet", 6);

    let listing = read(&[remote(
        "desk",
        vec![
            working, monitoring, approving, asking, both, failed, done, quiet,
        ],
    )]);
    let read = |title: &str| {
        let row = listing
            .active
            .iter()
            .find(|row| row.title == title)
            .unwrap();
        (row.standing, row.slot.clone())
    };
    let said = |words: &str| Slot::Said {
        words: words.to_owned(),
    };
    assert_eq!(
        read("Working"),
        (
            Some(Standing::Working),
            Slot::Running {
                words: "Working".to_owned(),
                since: instant(since)
            }
        )
    );
    assert_eq!(
        read("Monitoring"),
        (
            Some(Standing::Monitoring),
            Slot::Running {
                words: "Monitoring".to_owned(),
                since: instant(since)
            }
        )
    );
    for (title, words) in [
        ("Approving", "Needs approval"),
        ("Asking", "Needs an answer"),
        ("Both", "Needs you"),
    ] {
        assert_eq!(
            read(title),
            (Some(Standing::NeedsIntervention), said(words)),
            "{title}"
        );
    }
    assert_eq!(read("Failed"), (Some(Standing::Failed), said("Failed")));
    assert_eq!(read("Done"), (Some(Standing::Done), said("Done")));
    assert_eq!(read("Quiet"), (None, Slot::Moved { at: instant(moved) }));
}

#[test]
fn every_standing_crosses_as_its_own() {
    for (standing, crossed) in [
        (
            SessionStanding::NeedsIntervention(Waiting::default()),
            Standing::NeedsIntervention,
        ),
        (SessionStanding::Working, Standing::Working),
        (SessionStanding::Failed, Standing::Failed),
        (SessionStanding::Monitoring, Standing::Monitoring),
        (SessionStanding::Done, Standing::Done),
    ] {
        assert_eq!(Standing::from(standing), crossed);
    }
}

fn checked_out(kind: CheckoutKind, revision: Option<CheckoutRevision>) -> CheckoutSummary {
    CheckoutSummary {
        association: CheckoutAssociation {
            recovery_revision: None,
            reclaim: None,
            id: CheckoutId("checkout".to_owned()),
            repository: RepositoryId("repository".to_owned()),
            root: root().join("work").join("shaman"),
            kind,
        },
        availability: if revision.is_some() {
            SourceControlAvailability::Available
        } else {
            SourceControlAvailability::Unavailable {
                reason: "git is not installed".to_owned(),
            }
        },
        revision,
    }
}

#[test]
fn the_third_line_reads_the_checkout_state_led_by_its_glyph() {
    let branch = |name: &str| CheckoutRevision::Branch {
        name: name.to_owned(),
        commit: Some("1a2b3c4d5e6f".to_owned()),
    };
    let mut main = recent("Main", 1);
    main.checkout_state = Some(checked_out(CheckoutKind::Main, Some(branch("main"))));
    let mut linked = recent("Linked", 2);
    linked.checkout_state = Some(checked_out(
        CheckoutKind::Linked,
        Some(branch("feature/serve-qr")),
    ));
    let mut detached = recent("Detached", 3);
    detached.checkout_state = Some(checked_out(
        CheckoutKind::Main,
        Some(CheckoutRevision::Detached {
            commit: "1a2b3c4d5e6f".to_owned(),
        }),
    ));
    let mut unavailable = recent("Unavailable", 4);
    unavailable.checkout_state = Some(checked_out(CheckoutKind::Main, None));
    let mut outside = recent("Outside", 5);
    outside.checkout_state = Some(CheckoutSummary {
        availability: SourceControlAvailability::NotDetected,
        ..checked_out(CheckoutKind::Main, None)
    });
    let mut moving = recent("Moving", 6);
    moving.checkout_state = Some(checked_out(CheckoutKind::Main, Some(branch("main"))));
    moving.session.pending_move = Some(shaman_protocol::PendingMove {
        activity_id: shaman_protocol::ActivityId::new(),
        destination: shaman_protocol::ExecutionDirectory {
            path: root().join("work").join("dotfiles"),
        },
        checkout: None,
    });

    let listing = read(&[remote(
        "desk",
        vec![main, linked, detached, unavailable, outside, moving],
    )]);
    let line = |title: &str| {
        listing
            .active
            .iter()
            .find(|row| row.title == title)
            .unwrap()
            .checkout
            .clone()
    };
    let shown = |glyph: Option<char>, words: &str| {
        Some(CheckoutLine {
            glyph: glyph.map(String::from),
            words: words.to_owned(),
        })
    };
    assert_eq!(line("Main"), shown(Some(shaman_icons::GIT_BRANCH), "main"));
    assert_eq!(
        line("Linked"),
        shown(Some(shaman_icons::WORKTREE), "feature/serve-qr")
    );
    assert_eq!(
        line("Detached"),
        shown(Some(shaman_icons::GIT_COMMIT), "1a2b3c4")
    );
    assert_eq!(
        line("Unavailable"),
        shown(None, "Checkout state unavailable")
    );
    assert_eq!(line("Outside"), None);
    assert_eq!(
        line("Moving"),
        shown(Some(shaman_icons::GIT_BRANCH), "main → dotfiles")
    );
}

#[test]
fn a_rows_icon_crosses_as_its_glyph_and_one_this_build_does_not_know_as_none() {
    let mut known = recent("Known", 1);
    known.icon = Some("md-robot".to_owned());
    let mut unknown = recent("Unknown", 2);
    unknown.icon = Some("an-icon-added-since".to_owned());
    let none = recent("None", 3);

    let listing = read(&[remote("desk", vec![known, unknown, none])]);
    let glyphs = listing
        .active
        .iter()
        .map(|row| row.glyph.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(glyphs, [Some("\u{f06a9}"), None, None]);
    assert!(
        listing
            .active
            .iter()
            .all(|row| row.settle.as_deref() == Some("Settle"))
    );
}

#[test]
fn a_session_the_server_could_not_read_is_marked_and_cannot_be_settled() {
    let unreadable = SessionListItem::Unreadable(UnreadableSessionSummary {
        id: shaman_protocol::SessionId::new(),
        title: "Garbled".to_owned(),
        created_at: SessionTimestamp(1),
        updated_at: SessionTimestamp(NOW.0 - 9 * DAY),
        workspace: Some(Workspace::directory(root().join("work").join("shaman"))),
    });
    let mut desk = remote("desk", Vec::new());
    desk.sessions = Some(vec![unreadable]);

    let listing = read(&[desk]);
    let row = &listing.active[0];
    assert_eq!(row.title, "Garbled [unreadable]");
    assert_eq!(row.place, "shaman");
    assert_eq!(row.standing, None);
    assert_eq!(row.settle, None);
}

#[test]
fn nothing_listed_says_so_only_once_every_remote_has_answered() {
    let mut waiting = remote("lab", Vec::new());
    waiting.sessions = None;
    assert_eq!(read(&[remote("desk", Vec::new()), waiting]).empty, None);
    assert_eq!(
        read(&[remote("desk", Vec::new()), remote("lab", Vec::new())])
            .empty
            .as_deref(),
        Some("No sessions yet")
    );
}

#[test]
fn the_sidekick_workspace_is_named_as_its_server_names_it() {
    let home = root().join("work").join("sidekick-home");
    let mut desk = remote(
        "desk",
        vec![session("Ask", "sidekick-home", NOW.0 - 1, NOW.0 - 1)],
    );
    desk.paths = WorkspacePaths::default().with_sidekick_workspace(&home);
    assert_eq!(read(&[desk]).active[0].place, "Sidekick");
}

#[test]
fn a_shorter_settling_settles_sooner() {
    let quiet = session("Quiet", "shaman", 0, NOW.0 - 2_000);
    let (listing, next) = present(
        &[remote("desk", vec![quiet])],
        NOW,
        &expanded(),
        Duration::from_secs(1),
        &Narrowing::default(),
    );
    assert_eq!(shelved(&listing.settled), ["Quiet"]);
    assert_eq!(next, None);
}

#[test]
fn a_remote_yet_to_answer_is_said_to_be_reached_naming_it_only_beside_others() {
    let waiting = |name: &str| Answered {
        sessions: None,
        ..remote(name, Vec::new())
    };
    let alone = read(&[waiting("desk")]);
    assert_eq!(alone.waiting.as_deref(), Some("Reaching the server…"));
    assert_eq!(alone.empty, None);

    let beside = read(&[
        remote("desk", vec![recent("Mine", 1)]),
        waiting("lab"),
        waiting("homelab"),
    ]);
    assert_eq!(beside.waiting.as_deref(), Some("Reaching lab and homelab…"));
    assert_eq!(titles(&beside.active), ["Mine"]);

    let three = read(&[waiting("desk"), waiting("lab"), waiting("homelab")]);
    assert_eq!(
        three.waiting.as_deref(),
        Some("Reaching desk, lab and homelab…")
    );
    assert_eq!(read(&[remote("desk", Vec::new())]).waiting, None);
}

/// The listing held over a redeemer of no Remote, its Remotes' answers put in
/// by the test.
pub(crate) fn listings(runtime: &tokio::runtime::Runtime) -> (Listings, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let redeemer = Redeemer::new(
        directory.path(),
        shaman_pairing::PairingProtocol::CURRENT,
        Arc::new(shaman_pairing::GivenIdentity(
            shaman_pairing::IdentityMaterial::fresh(),
        )),
        shaman_pairing::RedeemerTimings::default(),
    )
    .unwrap();
    let timings = SessionCommandTimings {
        initial_recovery_backoff: Duration::from_millis(1),
        max_recovery_backoff: Duration::from_millis(1),
        attachment_fetch_timeout: Duration::from_secs(1),
        session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
    };
    let relays = crate::relays::Relays::for_tests(directory.path(), runtime.handle());
    let listings = Listings::new(
        runtime.handle().clone(),
        redeemer,
        relays,
        timings,
        SETTLE_AFTER,
        Duration::from_secs(3),
        crate::drafts::Drafts::default(),
        Arc::new(crate::recovery::DeviceVisibility::new()),
        crate::recovery::RecoveryTimings::default(),
    );
    (listings, directory)
}

#[test]
fn a_listing_with_a_session_left_alone_long_ago_is_not_made_again_and_again() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let view = listings.view();
    let now = SessionTimestamp::now();
    let mut idle = session("Idle", "shaman", 0, now.0 - 9 * DAY);
    idle.created_at = SessionTimestamp(1);
    let mut working = session("Working", "shaman", now.0 - 5, now.0 - 1);
    working.session.working_since = Some(SessionTimestamp(now.0 - 1));
    listings.hold(remote("desk", vec![idle, working]));

    view.toggle_settled();
    let made = listings.renders();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        listings.renders() - made <= 1,
        "made {} times while nothing changed",
        listings.renders() - made
    );
    assert_eq!(titles(&view.listing().borrow().active), ["Working"]);
    assert_eq!(shelved(&view.listing().borrow().settled), ["Idle"]);
}

#[test]
fn a_session_left_alone_settles_onto_the_shelf_as_it_comes_to_be() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let redeemer = Redeemer::new(
        directory.path(),
        shaman_pairing::PairingProtocol::CURRENT,
        Arc::new(shaman_pairing::GivenIdentity(
            shaman_pairing::IdentityMaterial::fresh(),
        )),
        shaman_pairing::RedeemerTimings::default(),
    )
    .unwrap();
    let timings = SessionCommandTimings {
        initial_recovery_backoff: Duration::from_millis(1),
        max_recovery_backoff: Duration::from_millis(1),
        attachment_fetch_timeout: Duration::from_secs(1),
        session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
    };
    let relays = crate::relays::Relays::for_tests(directory.path(), runtime.handle());
    let listings = Listings::new(
        runtime.handle().clone(),
        redeemer,
        relays,
        timings,
        Duration::from_millis(100),
        Duration::from_secs(3),
        crate::drafts::Drafts::default(),
        Arc::new(crate::recovery::DeviceVisibility::new()),
        crate::recovery::RecoveryTimings::default(),
    );
    let view = listings.view();
    let now = SessionTimestamp::now();
    listings.hold(remote("desk", vec![session("Quiet", "shaman", 1, now.0)]));
    assert_eq!(titles(&view.listing().borrow().active), ["Quiet"]);

    let mut listing = view.listing();
    runtime
        .block_on(async {
            tokio::time::timeout(
                Duration::from_secs(5),
                listing.wait_for(|listing| listing.active.is_empty()),
            )
            .await
        })
        .expect("settled in time")
        .expect("the listing stands");
    assert!(
        listing.borrow().settled.is_empty(),
        "settling keeps the shelf collapsed"
    );
    assert!(
        listing.borrow().empty.is_none(),
        "a collapsed shelf still has work"
    );
}

/// A listing's answer: `sessions` as a Server lists them.
fn answered(sessions: &[SessionSummary]) -> shaman_client::TransportResponse {
    let listed = sessions.iter().cloned().map(listed).collect::<Vec<_>>();
    http::Response::new(shaman_client::full_body(
        serde_json::to_vec(&listed).unwrap(),
    ))
}

/// Asks for listings over `transport`, waiting `backoff` between failed asks,
/// handing what is taken to the receiver it answers with.
fn asking(
    runtime: &tokio::runtime::Runtime,
    transport: Arc<shaman_client::testing::ScriptedTransport>,
    backoff: Duration,
) -> (Arc<Notify>, std::sync::mpsc::Receiver<Vec<SessionListItem>>) {
    let commands = SessionCommands::new(
        transport.clone(),
        SessionCommandTimings {
            initial_recovery_backoff: backoff,
            max_recovery_backoff: backoff,
            attachment_fetch_timeout: Duration::from_secs(1),
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
    );
    let wanted = Arc::new(Notify::new());
    let (taken, heard) = std::sync::mpsc::channel();
    runtime.spawn(ask_for_listings(
        commands,
        transport.try_now(),
        Arc::new(crate::recovery::DeviceVisibility::new()),
        wanted.clone(),
        "desk".to_owned(),
        move |sessions, _| taken.send(sessions).is_ok(),
    ));
    (wanted, heard)
}

#[test]
fn a_listing_not_answered_is_asked_for_again_on_the_readers_backoff() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let transport = Arc::new(shaman_client::testing::ScriptedTransport::new(vec![
        Err(shaman_client::testing::unreachable()),
        Err(shaman_client::testing::unreachable()),
        Ok(answered(&[recent("Mine", 1)])),
    ]));
    let (wanted, heard) = asking(&runtime, transport.clone(), Duration::from_millis(5));
    wanted.notify_one();
    let taken = heard
        .recv_timeout(Duration::from_secs(5))
        .expect("answered in the end");
    assert_eq!(taken.len(), 1);
    assert_eq!(transport.asked(), 3);
}

#[test]
fn a_listing_refused_for_what_this_phone_may_not_do_is_asked_for_no_more_until_wanted() {
    let refusal = SessionError::capability_required(PeerCapability::SessionsRead);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let transport = Arc::new(shaman_client::testing::ScriptedTransport::new(vec![
        Ok(shaman_client::testing::refusal(
            http::StatusCode::FORBIDDEN,
            &refusal,
        )),
        Ok(answered(&[recent("Mine", 1)])),
    ]));
    let (wanted, heard) = asking(&runtime, transport.clone(), Duration::from_millis(1));
    wanted.notify_one();
    assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(transport.asked(), 1, "no backoff asks it again");

    // As its catalog does, read again once the Remote allows it.
    wanted.notify_one();
    let taken = heard
        .recv_timeout(Duration::from_secs(5))
        .expect("answered once allowed");
    assert_eq!(taken.len(), 1);
    assert_eq!(transport.asked(), 2);
}

/// `remote`, letting this phone do what `grant` says.
fn granting(mut remote: Answered, grant: PeerGrant) -> Answered {
    remote.grant = Some(grant);
    remote
}

#[test]
fn a_remote_that_lets_none_of_its_sessions_be_read_gives_one_subdued_row_and_nothing_to_try() {
    let paused = || PeerGrant::new([], PostureCeiling::Ask);
    let mut settled = recent("Set aside", 30);
    settled.settled_at = Some(SessionTimestamp(NOW.0 - 5));
    let desk = granting(remote("desk", vec![recent("Mine", 20), settled]), paused());
    let lab = remote("lab", vec![recent("Theirs", 10)]);
    let listing = read(&[desk.clone(), lab.clone()]);
    assert_eq!(titles(&listing.active), ["Theirs"]);
    assert!(listing.settled.is_empty());
    assert_eq!(
        listing.withheld,
        [WithheldRow {
            remote: "desk-key".to_owned(),
            words: "desk [access paused]".to_owned(),
        }]
    );
    assert!(listing.unreachable.is_empty(), "it answers");
    assert_eq!(listing.waiting, None);

    // Alone and never read, it is neither being reached nor said to be empty.
    let mut unread = desk.clone();
    unread.sessions = None;
    unread.grant = Some(PeerGrant::new(
        [PeerCapability::UsageRead],
        PostureCeiling::Ask,
    ));
    let alone = read(std::slice::from_ref(&unread));
    assert_eq!(alone.withheld[0].words, "Server [sessions not allowed]");
    assert_eq!((alone.waiting, alone.empty), (None, None));

    // Out of reach, that is what is said of it.
    let mut apart = desk;
    apart.unreached = Some(Unreached::NoWay);
    let listing = read(&[apart, lab]);
    assert_eq!(listing.unreachable.len(), 1);
    assert!(listing.withheld.is_empty());
    assert_eq!(titles(&listing.active), ["Theirs"]);
}

#[test]
fn a_catalog_refused_for_what_the_grant_does_not_explain_stands_in_the_servers_words_until_read() {
    use shaman_protocol::{
        SESSION_CATALOG_SNAPSHOT_EVENT, SessionCatalogRevision, SessionCatalogSnapshot,
    };

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let now = SessionTimestamp::now().0;
    listings.hold(granting(
        remote("desk", vec![session("Mine", "shaman", now, now)]),
        shaman_protocol::PeerGrantPreset::Full.grant(),
    ));
    let view = listings.view();
    let mut shown = view.listing();
    assert_eq!(shown.borrow().active.len(), 1);

    // It wants something this build does not know, so only it says why.
    let refusal = SessionError::new(
        SessionErrorCode::PeerCapabilityRequired,
        "Sessions are kept in the archive there",
    );
    let snapshot = SessionCatalogSnapshot {
        workspace_paths: Default::default(),
        revision: SessionCatalogRevision(1),
        session_ids: Vec::new(),
        checkout_states: Vec::new(),
    };
    let transport = Arc::new(shaman_client::testing::ScriptedTransport::new(vec![
        Ok(shaman_client::testing::refusal(
            http::StatusCode::FORBIDDEN,
            &refusal,
        )),
        Ok(shaman_client::testing::open_stream_of(&[(
            SESSION_CATALOG_SNAPSHOT_EVENT,
            Some(1),
            serde_json::to_string(&snapshot).unwrap(),
        )])),
    ]));
    let reader = runtime.spawn(follow_catalog(
        Arc::downgrade(&listings.shared),
        SessionCommands::new(transport.clone(), listings.shared.timings),
        Reach::new(
            runtime.handle().clone(),
            Duration::from_secs(1),
            Duration::from_secs(3),
            Network::default(),
        ),
        TryNow::never(),
        Arc::new(crate::recovery::DeviceVisibility::new()),
        None,
        Remote {
            name: "desk".to_owned(),
            fingerprint: "desk-key".to_owned(),
            generation: 0,
        },
        Wanted {
            listing: Arc::new(Notify::new()),
            agent: Arc::new(Notify::new()),
            resolution: Arc::new(Notify::new()),
        },
    ));
    let mut until = |withheld: &[&str]| {
        runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(5),
                shown.wait_for(|listing| {
                    listing
                        .withheld
                        .iter()
                        .map(|row| row.words.as_str())
                        .eq(withheld.iter().copied())
                }),
            )
            .await
            .expect("shown in time")
            .expect("the window stands")
            .clone()
        })
    };
    let refused = until(&["Server: Sessions are kept in the archive there"]);
    assert!(refused.active.is_empty(), "no row looks live");
    assert_eq!((refused.waiting, refused.empty), (None, None));
    assert!(refused.unreachable.is_empty(), "it answers");
    assert_eq!(transport.asked(), 1, "and it is asked no more");

    transport.say_allowed();
    assert_eq!(until(&[]).active.len(), 1, "back once it is read");
    reader.abort();
}

#[test]
fn a_refusal_the_grant_comes_to_lift_is_said_no_more() {
    let mut desk = granting(
        remote("desk", vec![recent("Mine", 20)]),
        PeerGrant::new([], PostureCeiling::Ask),
    );
    desk.refused = SessionError::capability_required(PeerCapability::SessionsRead).peer_refusal();
    let words = |desk: &Answered| {
        read(std::slice::from_ref(desk))
            .withheld
            .first()
            .map(|row| row.words.clone())
    };
    assert_eq!(words(&desk).as_deref(), Some("Server [access paused]"));
    desk.hear_grant(Some(shaman_protocol::PeerGrantPreset::Observe.grant()));
    assert_eq!(words(&desk), None);

    // Refused by a Server whose narrower Grant is yet to be heard, what it
    // said before lifts nothing.
    desk.refused = SessionError::capability_required(PeerCapability::SessionsRead).peer_refusal();
    desk.hear_grant(desk.grant.clone());
    assert_eq!(
        words(&desk).as_deref(),
        Some(
            "Server: Reading sessions is not allowed on the server. Its owner can allow it there."
        )
    );
}

#[test]
fn the_rows_of_a_remote_that_may_only_be_read_stand_and_settle_nothing() {
    let mut settled = recent("Set aside", 30);
    settled.settled_at = Some(SessionTimestamp(NOW.0 - 5));
    let listing = read(&[granting(
        remote("desk", vec![recent("Mine", 20), settled]),
        shaman_protocol::PeerGrantPreset::Observe.grant(),
    )]);
    assert_eq!(listing.active[0].settle, None);
    assert_eq!(listing.settled[0].unsettle, None);
    assert!(listing.withheld.is_empty());
}

#[test]
fn a_listing_not_answered_is_asked_for_at_once_when_told_to_try_now() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let transport = Arc::new(shaman_client::testing::ScriptedTransport::new(vec![
        Err(shaman_client::testing::unreachable()),
        Ok(answered(&[])),
    ]));
    let (wanted, heard) = asking(&runtime, transport.clone(), Duration::from_secs(3600));
    wanted.notify_one();
    assert!(
        heard.recv_timeout(Duration::from_millis(100)).is_err(),
        "the hour's backoff is waited"
    );
    assert_eq!(transport.asked(), 1);
    transport.say_try_now();
    heard
        .recv_timeout(Duration::from_secs(5))
        .expect("asked again at once");
    assert_eq!(transport.asked(), 2);
}

/// The Workspace directory `name` in the tests' root, as a Server lists it.
fn listed_workspace(name: &str) -> Workspace {
    Workspace::directory(root().join("work").join(name))
}

/// The Workspace `name`'s identity, as a scope names it.
fn workspace_id(name: &str) -> WorkspaceId {
    listed_workspace(name).id
}

/// `remote`, its Workspace listing answered with the Workspaces `names`.
fn with_workspaces(mut remote: Answered, names: &[&str]) -> Answered {
    remote.workspaces = Some(names.iter().map(|name| listed_workspace(name)).collect());
    remote
}

/// What the menu the title opens says, section by section: each section's
/// header, then each choice's words, a chosen one marked so.
fn menu(listing: &Listing) -> Vec<(Option<&str>, Vec<String>)> {
    listing
        .scopes
        .iter()
        .map(|section| {
            (
                section.header.as_deref(),
                section
                    .choices
                    .iter()
                    .map(|choice| {
                        if choice.chosen {
                            format!("[{}]", choice.words)
                        } else {
                            choice.words.clone()
                        }
                    })
                    .collect(),
            )
        })
        .collect()
}

/// The choice of the menu whose words are `words`.
fn choice<'a>(listing: &'a Listing, words: &str) -> &'a ScopeChoice {
    listing
        .scopes
        .iter()
        .flat_map(|section| &section.choices)
        .find(|choice| choice.words == words)
        .unwrap_or_else(|| panic!("no choice reads {words}: {:?}", menu(listing)))
}

fn scoped(scope: Scope) -> Narrowing {
    Narrowing {
        scope,
        ..Narrowing::default()
    }
}

fn searched(query: &str) -> Narrowing {
    Narrowing {
        query: query.to_owned(),
        ..Narrowing::default()
    }
}

/// The desk, in `shaman` and `dotfiles`, and the lab, in `homelab`.
fn desk_and_lab() -> [Answered; 2] {
    [
        with_workspaces(
            remote(
                "desk",
                vec![
                    session("Map the workspace", "shaman", NOW.0 - 30, NOW.0 - 30),
                    session("Tidy zsh", "dotfiles", NOW.0 - 20, NOW.0 - 20),
                ],
            ),
            &["shaman", "dotfiles", "notes"],
        ),
        with_workspaces(
            remote(
                "lab",
                vec![session(
                    "Upgrade the lab",
                    "homelab",
                    NOW.0 - 10,
                    NOW.0 - 10,
                )],
            ),
            &["homelab"],
        ),
    ]
}

#[test]
fn the_menu_offers_all_workspaces_then_each_remote_with_all_of_it_and_its_workspaces() {
    let listing = read(&desk_and_lab());
    assert_eq!(listing.title, "All workspaces");
    assert_eq!(
        menu(&listing),
        [
            (None, vec!["[All workspaces]".to_owned()]),
            (
                Some("desk"),
                vec![
                    "All of desk".to_owned(),
                    "shaman".to_owned(),
                    "dotfiles".to_owned(),
                    "notes".to_owned(),
                ]
            ),
            (
                Some("lab"),
                vec!["All of lab".to_owned(), "homelab".to_owned()]
            ),
        ]
    );
    assert_eq!(
        choice(&listing, "All workspaces").kind,
        ScopeKind::AllWorkspaces
    );
    assert_eq!(choice(&listing, "All of desk").kind, ScopeKind::Remote);
    assert_eq!(choice(&listing, "homelab").kind, ScopeKind::Workspace);
    assert_eq!(listing.search_prompt, "Search by title");
}

#[test]
fn with_one_remote_the_menu_offers_all_workspaces_and_its_workspaces() {
    let [desk, _] = desk_and_lab();
    let listing = read(&[desk]);
    assert_eq!(listing.title, "All workspaces");
    assert_eq!(
        menu(&listing),
        [
            (None, vec!["[All workspaces]".to_owned()]),
            (
                None,
                vec![
                    "shaman".to_owned(),
                    "dotfiles".to_owned(),
                    "notes".to_owned()
                ]
            ),
        ]
    );
}

#[test]
fn a_menus_workspaces_are_its_servers_then_those_its_sessions_are_in_and_never_the_sidekicks() {
    let home = root().join("work").join("sidekick-home");
    let mut desk = with_workspaces(
        remote(
            "desk",
            vec![
                session("Ask", "sidekick-home", NOW.0 - 1, NOW.0 - 1),
                session("Elsewhere", "scratch", NOW.0 - 2, NOW.0 - 2),
                session("Mapped", "shaman", NOW.0 - 3, NOW.0 - 3),
            ],
        ),
        &["sidekick-home", "shaman"],
    );
    desk.paths = WorkspacePaths::default().with_sidekick_workspace(&home);
    desk.workspaces.as_mut().unwrap()[1].icon = Some("md-robot".to_owned());
    let listing = read(&[desk]);
    assert_eq!(
        menu(&listing)[1].1,
        ["shaman", "scratch"],
        "the Server's own first, then one only a Session is in, and the Sidekick's never"
    );
    assert_eq!(
        choice(&listing, "shaman").glyph.as_deref(),
        Some("\u{f06a9}")
    );

    // Before the Server has listed its Workspaces, its Sessions' stand.
    let mut unlisted = remote("desk", vec![session("Mapped", "shaman", 1, 1)]);
    unlisted.workspaces = None;
    assert_eq!(menu(&read(&[unlisted]))[1].1, ["shaman"]);
}

#[test]
fn narrowing_to_a_remote_lists_its_sessions_alone_and_is_titled_by_it() {
    let remotes = desk_and_lab();
    let desk = choice(&read(&remotes), "All of desk").scope.clone();
    let listing = narrowed(&remotes, &scoped(Scope::of(&desk)));
    assert_eq!(listing.title, "desk");
    assert_eq!(titles(&listing.active), ["Tidy zsh", "Map the workspace"]);
    assert_eq!(
        listing.active[0].place, "desk · dotfiles",
        "a row names its Origin whatever the scope"
    );
    assert_eq!(menu(&listing)[0].1, ["All workspaces"]);
    assert_eq!(menu(&listing)[1].1[0], "[All of desk]");
}

#[test]
fn narrowing_to_a_workspace_lists_its_sessions_alone_and_is_titled_by_where_it_is() {
    let remotes = desk_and_lab();
    let listing = narrowed(
        &remotes,
        &scoped(Scope::Workspace {
            fingerprint: "desk-key".to_owned(),
            workspace: workspace_id("dotfiles"),
        }),
    );
    assert_eq!(listing.title, "desk · dotfiles");
    assert_eq!(titles(&listing.active), ["Tidy zsh"]);
    assert_eq!(menu(&listing)[1].1[2], "[dotfiles]");

    let [desk, _] = desk_and_lab();
    let alone = narrowed(
        &[desk],
        &scoped(Scope::Workspace {
            fingerprint: "desk-key".to_owned(),
            workspace: workspace_id("dotfiles"),
        }),
    );
    assert_eq!(
        alone.title, "dotfiles",
        "no Origin is named with one Remote"
    );
}

#[test]
fn a_scope_of_a_remote_not_held_or_the_only_one_held_is_all_workspaces() {
    let remotes = desk_and_lab();
    for scope in [
        Scope::Remote {
            fingerprint: "gone-key".to_owned(),
        },
        Scope::Workspace {
            fingerprint: "gone-key".to_owned(),
            workspace: workspace_id("shaman"),
        },
    ] {
        let listing = narrowed(&remotes, &scoped(scope));
        assert_eq!(listing.title, "All workspaces");
        assert_eq!(listing.active.len(), 3);
    }
    let [desk, _] = desk_and_lab();
    let listing = narrowed(
        &[desk],
        &scoped(Scope::Remote {
            fingerprint: "desk-key".to_owned(),
        }),
    );
    assert_eq!(listing.title, "All workspaces");
    assert_eq!(menu(&listing)[0].1, ["[All workspaces]"]);
}

#[test]
fn a_scope_crosses_as_a_plain_string_and_one_that_names_nothing_is_all_workspaces() {
    for scope in [
        Scope::AllWorkspaces,
        Scope::Remote {
            fingerprint: "desk-key".to_owned(),
        },
        Scope::Workspace {
            fingerprint: "desk-key".to_owned(),
            workspace: workspace_id("shaman"),
        },
    ] {
        assert_eq!(Scope::of(&scope.reference()), scope);
    }
    for nothing in [
        "",
        "nowhere",
        "remote/",
        "workspace/desk-key",
        "workspace//x",
    ] {
        assert_eq!(Scope::of(nothing), Scope::AllWorkspaces, "{nothing}");
    }
}

#[test]
fn a_search_answers_with_one_flat_list_each_row_keeping_its_shelfs_shape() {
    let mut settled = (0..14)
        .map(|index| {
            let mut settled = session(
                &format!("Fix the tests {index}"),
                "shaman",
                0,
                NOW.0 - 9 * DAY,
            );
            settled.settled_at = Some(SessionTimestamp(NOW.0 - DAY - index));
            settled
        })
        .collect::<Vec<_>>();
    settled.push(recent("Fix the build", 10));
    settled.push(recent("Write the docs", 5));
    settled.push(recent("FIX the release", 1));
    let listing = narrowed(&[remote("desk", settled)], &searched("fix"));

    assert!(listing.active.is_empty(), "the shelves stand down");
    assert!(listing.settled.is_empty());
    assert_eq!(listing.show_more, None);
    let found = listing.found.expect("found");
    let shapes = found
        .iter()
        .map(|row| match row {
            FoundRow::Active { row } => format!("active {}", row.title),
            FoundRow::Settled { row } => format!("settled {}", row.title),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        shapes[..3],
        [
            "active FIX the release",
            "active Fix the build",
            "settled Fix the tests 0"
        ]
    );
    assert_eq!(
        shapes.len(),
        16,
        "every settled match, past what the shelf opens on"
    );
    assert_eq!(listing.empty, None);
}

#[test]
fn a_search_answers_within_the_scope() {
    let remotes = desk_and_lab();
    let listing = narrowed(
        &remotes,
        &Narrowing {
            scope: Scope::Remote {
                fingerprint: "lab-key".to_owned(),
            },
            query: "t".to_owned(),
            ..Narrowing::default()
        },
    );
    let found = listing.found.expect("found");
    assert_eq!(found.len(), 1);
    assert!(matches!(&found[0], FoundRow::Active { row } if row.title == "Upgrade the lab"));
}

#[test]
fn what_stands_where_nothing_is_listed_says_why() {
    let remotes = desk_and_lab();
    assert_eq!(
        narrowed(&remotes, &searched("nothing like it"))
            .empty
            .as_deref(),
        Some("No sessions match")
    );
    assert_eq!(
        narrowed(&remotes, &searched("nothing like it")).found,
        Some(Vec::new())
    );
    assert_eq!(
        narrowed(
            &remotes,
            &scoped(Scope::Workspace {
                fingerprint: "desk-key".to_owned(),
                workspace: workspace_id("notes"),
            })
        )
        .empty
        .as_deref(),
        Some("No sessions in this workspace")
    );
    let mut quiet = desk_and_lab();
    quiet[1].sessions = Some(Vec::new());
    assert_eq!(
        narrowed(
            &quiet,
            &scoped(Scope::Remote {
                fingerprint: "lab-key".to_owned(),
            })
        )
        .empty
        .as_deref(),
        Some("No sessions on lab")
    );
}

#[test]
fn only_a_remote_in_scope_yet_to_answer_is_said_to_be_reached() {
    let mut remotes = desk_and_lab();
    remotes[1].sessions = None;
    let lab = Scope::Remote {
        fingerprint: "lab-key".to_owned(),
    };
    let desk = Scope::Remote {
        fingerprint: "desk-key".to_owned(),
    };
    assert_eq!(
        narrowed(&remotes, &scoped(lab)).waiting.as_deref(),
        Some("Reaching lab…")
    );
    let listing = narrowed(&remotes, &scoped(desk));
    assert_eq!(listing.waiting, None);
    assert_eq!(titles(&listing.active), ["Tidy zsh", "Map the workspace"]);
}

#[test]
fn a_windows_view_is_narrowed_and_searched_as_it_is_told() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let view = listings.view();
    for remote in desk_and_lab() {
        listings.hold(remote);
    }
    let listing = view.listing().borrow().clone();

    for (scope, title) in [
        (
            choice(&listing, "dotfiles").scope.as_str(),
            "desk · dotfiles",
        ),
        (choice(&listing, "All of lab").scope.as_str(), "lab"),
        (
            choice(&listing, "All workspaces").scope.as_str(),
            "All workspaces",
        ),
        ("remote/gone-key", "All workspaces"),
    ] {
        view.narrow(scope);
        assert_eq!(view.listing().borrow().title, title);
    }

    view.search("upgrade");
    let found = view.listing().borrow().found.clone().expect("found");
    assert_eq!(found.len(), 1);
    view.search("");
    assert_eq!(view.listing().borrow().found, None);
}

/// `answered` as a Remote held that has yet to answer.
fn unanswered(answered: &Answered) -> Answered {
    Answered {
        sessions: None,
        workspaces: None,
        ..answered.clone()
    }
}

/// Has the Remote `name` the listings hold answer as `answered` says.
fn answer(listings: &Listings, answered: Answered) {
    let generation = listings
        .shared
        .lock()
        .remotes
        .iter()
        .find(|followed| followed.answered.name == answered.name)
        .map(|followed| followed.generation)
        .expect("held");
    let name = answered.name.clone();
    listings
        .shared
        .change(&name, generation, |held| *held = answered);
}

/// The Remotes a Landing standing at `standing` is offered, as its control
/// reads and each with its tag, the one stood at marked.
fn offered(listings: &Listings, standing: Option<&str>) -> Option<(String, Vec<String>)> {
    let offered = listings.remotes_offered(standing, None)?;
    let rows = offered
        .remotes
        .into_iter()
        .map(|remote| {
            let tag = remote.tag.map(|tag| format!(" ({tag})"));
            let name = remote.name + tag.as_deref().unwrap_or_default();
            if remote.chosen {
                format!("[{name}]")
            } else {
                name
            }
        })
        .collect();
    Some((offered.words, rows))
}

#[test]
fn a_landing_is_offered_the_remotes_only_where_there_is_one_to_choose() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let [desk, lab] = desk_and_lab();
    listings.hold(desk);
    assert_eq!(offered(&listings, Some("desk-key")), None, "one alone");
    listings.answer("desk", |desk| desk.behind = Some(Behind::Server));
    assert_eq!(offered(&listings, Some("desk-key")), None, "one alone");
    listings.answer("desk", |desk| desk.behind = None);

    listings.hold(lab);
    listings.answer("lab", |lab| lab.unreached = Some(Unreached::NoWay));
    assert_eq!(
        offered(&listings, Some("desk-key")),
        Some((
            "On desk".to_owned(),
            vec!["[desk]".to_owned(), "lab (Unreachable)".to_owned()]
        )),
        "one out of reach may still be begun on"
    );
    assert_eq!(
        offered(&listings, None).expect("offered").0,
        "Choose a server"
    );

    // One it cannot speak with is nothing to choose between, but it is said
    // where the Landing stands on it.
    listings.answer("lab", |lab| {
        lab.unreached = None;
        lab.behind = Some(Behind::Server);
    });
    assert_eq!(offered(&listings, Some("desk-key")), None);
    assert_eq!(
        offered(&listings, Some("lab-key")),
        Some((
            "On lab".to_owned(),
            vec!["desk".to_owned(), "[lab (Update Shaman there)]".to_owned()]
        ))
    );
}

#[test]
fn a_search_says_it_found_nothing_while_it_goes_on_saying_who_is_being_reached() {
    let mut remotes = desk_and_lab();
    remotes[1].sessions = None;
    let listing = narrowed(&remotes, &searched("nothing like it"));
    assert_eq!(listing.found, Some(Vec::new()));
    assert_eq!(listing.empty.as_deref(), Some("No sessions match"));
    assert_eq!(listing.waiting.as_deref(), Some("Reaching lab…"));

    let listing = narrowed(&remotes, &searched("zsh"));
    assert_eq!(listing.found.map(|found| found.len()), Some(1));
    assert_eq!(listing.empty, None);
    assert_eq!(listing.waiting.as_deref(), Some("Reaching lab…"));

    assert_eq!(
        narrowed(&remotes, &Narrowing::default()).empty,
        None,
        "without a search, nothing is said to be empty while a Remote is reached"
    );
}

#[test]
fn a_workspace_no_longer_offered_widens_the_scope_to_its_remote() {
    let gone = Scope::Workspace {
        fingerprint: "desk-key".to_owned(),
        workspace: workspace_id("gone"),
    };
    let remotes = desk_and_lab();
    let listing = narrowed(&remotes, &scoped(gone.clone()));
    assert_eq!(listing.title, "desk");
    assert_eq!(titles(&listing.active), ["Tidy zsh", "Map the workspace"]);
    assert_eq!(menu(&listing)[1].1[0], "[All of desk]");

    let [desk, _] = desk_and_lab();
    let alone = narrowed(&[desk], &scoped(gone));
    assert_eq!(
        alone.title, "All workspaces",
        "with one Remote it widens to all its Workspaces, naming no Origin"
    );
    assert_eq!(menu(&alone)[0].1, ["[All workspaces]"]);
}

#[test]
fn a_scope_handed_back_is_held_until_its_remote_says_what_it_offers() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let view = listings.view();
    let [desk, lab] = desk_and_lab();
    listings.hold(unanswered(&desk));
    listings.hold(lab);
    let dotfiles = Scope::Workspace {
        fingerprint: "desk-key".to_owned(),
        workspace: workspace_id("dotfiles"),
    };

    view.restore(&dotfiles.reference());
    let held = view.listing().borrow().clone();
    assert_eq!(held.scope, dotfiles.reference(), "held as handed back");
    assert_eq!(held.title, "desk", "titled by its Remote until it answers");
    assert_eq!(held.waiting.as_deref(), Some("Reaching desk…"));

    answer(&listings, desk);
    let restored = view.listing().borrow().clone();
    assert_eq!(restored.scope, dotfiles.reference());
    assert_eq!(restored.title, "desk · dotfiles");
    assert_eq!(titles(&restored.active), ["Tidy zsh"]);
}

#[test]
fn a_workspace_narrowed_to_while_its_remote_has_yet_to_answer_is_not_held() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let view = listings.view();
    let [desk, lab] = desk_and_lab();
    listings.hold(unanswered(&desk));
    listings.hold(lab);
    let dotfiles = Scope::Workspace {
        fingerprint: "desk-key".to_owned(),
        workspace: workspace_id("dotfiles"),
    };

    // Only a scope handed back after a cold start waits on its Remote.
    view.narrow(&dotfiles.reference());
    let narrowed = view.listing().borrow().clone();
    assert_eq!(narrowed.scope, "remote/desk-key");
    assert_eq!(narrowed.title, "desk");
}

#[test]
fn a_scope_handed_back_that_is_gone_is_all_workspaces() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let view = listings.view();
    let [desk, lab] = desk_and_lab();
    listings.hold(unanswered(&desk));
    listings.hold(lab);

    // A Remote not held is gone at once.
    for gone in ["remote/gone-key", "workspace/gone-key/shaman", "nowhere"] {
        view.restore(gone);
        assert_eq!(view.listing().borrow().scope, "all-workspaces", "{gone}");
    }

    // A Workspace no longer offered is gone once its Remote answers, and
    // the listing then ranges over all, not the whole of its Remote,
    // as a scope narrowed to while the core runs does.
    let gone = Scope::Workspace {
        fingerprint: "desk-key".to_owned(),
        workspace: workspace_id("gone"),
    };
    view.restore(&gone.reference());
    assert_eq!(view.listing().borrow().scope, gone.reference());
    answer(&listings, desk.clone());
    let fallen = view.listing().borrow().clone();
    assert_eq!(fallen.scope, "all-workspaces");
    assert_eq!(fallen.title, "All workspaces");
    assert_eq!(fallen.active.len(), 3);

    // Judged once: the Workspace offered again later finds the listing
    // over all of them still.
    answer(&listings, with_workspaces(desk, &["shaman", "gone"]));
    assert_eq!(view.listing().borrow().scope, "all-workspaces");
}

/// The Remote `name` reading Unreachable as `why` says, its last answer
/// `sessions`.
fn unreachable(name: &str, sessions: Vec<SessionSummary>, why: Unreached) -> Answered {
    Answered {
        unreached: Some(why),
        ..remote(name, sessions)
    }
}

#[test]
fn an_unreachable_remotes_rows_stay_dimmed_and_it_stands_as_a_slim_row_at_the_foot() {
    let mut old_work = recent("Old work", 2);
    old_work.settled_at = Some(SessionTimestamp(NOW.0 - 5));
    let lab = unreachable(
        "lab",
        vec![recent("Tidy the build", 3), old_work],
        Unreached::NoWay,
    );
    let listing = read(&[remote("desk", vec![recent("Mine", 1)]), lab]);

    assert_eq!(titles(&listing.active), ["Mine", "Tidy the build"]);
    assert_eq!(
        listing
            .active
            .iter()
            .map(|row| row.dimmed)
            .collect::<Vec<_>>(),
        [false, true],
        "the Unreachable Remote's rows are what it last gave, dimmed"
    );
    assert_eq!(shelved(&listing.settled), ["Old work"]);
    assert!(listing.settled.iter().all(|row| row.dimmed));
    assert_eq!(listing.waiting, None, "it is not said to be being reached");
    let [row] = listing.unreachable.as_slice() else {
        panic!("one slim row: {:?}", listing.unreachable);
    };
    assert_eq!(row.words, "lab unreachable");
    assert_eq!(row.try_again, "Try again");
    assert_eq!(row.remote, "lab-key", "tried again by its key");
    assert_eq!(row.sheet.title, "lab is unreachable");
    assert_eq!(row.sheet.hint, UnreachableHint::Plain);
    assert_eq!(row.sheet.open_settings, None);
    assert_eq!(
        row.sheet.explanation,
        "No way to lab answered. Shaman keeps trying while it is open."
    );
}

#[test]
fn a_phone_holding_one_unreachable_remote_names_no_origin() {
    let listing = read(&[unreachable(
        "desk",
        vec![recent("Mine", 1)],
        Unreached::NoWay,
    )]);
    let [row] = listing.unreachable.as_slice() else {
        panic!("one slim row");
    };
    assert_eq!(row.words, "Server unreachable");
    assert_eq!(row.sheet.title, "The server is unreachable");
    assert_eq!(
        row.sheet.explanation,
        "No way to the server answered. Shaman keeps trying while it is open."
    );
}

#[test]
fn where_every_way_is_on_the_local_network_the_offer_says_access_may_be_off() {
    let desk = Answered {
        local_only: true,
        ..unreachable("desk", vec![recent("Mine", 1)], Unreached::NoWay)
    };
    let listing = read(&[desk, remote("lab", Vec::new())]);
    let sheet = &listing.unreachable[0].sheet;
    assert_eq!(sheet.hint, UnreachableHint::LocalNetwork);
    assert_eq!(sheet.open_settings.as_deref(), Some("Open Settings"));
    assert_eq!(
        sheet.explanation,
        "Every way to desk is on the local network, and local network access may be off for \
         Shaman. Turn it on in Settings, then try again."
    );

    let desk_for_denied = Answered {
        local_only: true,
        ..unreachable("desk", vec![recent("Mine", 1)], Unreached::NoWay)
    };
    let confirmed_denied = Answered {
        local_network_denied: true,
        local_only: false,
        ..desk_for_denied
    };
    let denied_listing = read(&[confirmed_denied]);
    let denied_sheet = &denied_listing.unreachable[0].sheet;
    assert_eq!(denied_sheet.hint, UnreachableHint::LocalNetwork);
    assert_eq!(denied_sheet.open_settings.as_deref(), Some("Open Settings"));
    assert_eq!(
        denied_sheet.explanation,
        "No way to the server answered, and local network access is off for Shaman. Turn it on \
         in Settings to rediscover the server on this network, then try again."
    );
}

#[test]
fn with_no_network_every_remote_reads_unreachable_and_says_why() {
    let listing = read(&[
        Answered {
            local_only: true,
            ..unreachable("desk", vec![recent("Mine", 1)], Unreached::NoNetwork)
        },
        unreachable("lab", Vec::new(), Unreached::NoNetwork),
    ]);
    assert_eq!(listing.unreachable.len(), 2);
    for row in &listing.unreachable {
        assert_eq!(row.sheet.hint, UnreachableHint::NoNetwork);
        assert_eq!(row.sheet.open_settings, None, "{row:?}");
        assert_eq!(
            row.sheet.explanation,
            "This phone has no network connection. Shaman tries again as soon as it has one."
        );
    }
}

#[test]
fn an_unreachable_remote_never_answered_is_not_said_to_hold_nothing() {
    let never = Answered {
        sessions: None,
        ..unreachable("desk", Vec::new(), Unreached::NoWay)
    };
    let listing = read(&[never]);
    assert_eq!(listing.waiting, None);
    assert_eq!(listing.empty, None, "nothing is known of it to be empty");
    assert_eq!(listing.unreachable.len(), 1);
}

#[test]
fn only_the_unreachable_remotes_in_scope_stand_as_rows() {
    let [desk, lab] = desk_and_lab();
    let lab = Answered {
        unreached: Some(Unreached::NoWay),
        ..lab
    };
    let narrowed_to_desk = narrowed(
        &[desk.clone(), lab.clone()],
        &scoped(Scope::Remote {
            fingerprint: desk.fingerprint.clone(),
        }),
    );
    assert!(narrowed_to_desk.unreachable.is_empty());
    let all = read(&[desk, lab]);
    assert_eq!(all.unreachable.len(), 1);
}

#[tokio::test]
async fn what_a_new_session_would_get_is_asked_each_time_it_is_wanted_and_again_while_unanswered() {
    let wanted = Arc::new(Notify::new());
    let asked = Arc::new(AtomicU64::new(0));
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let counting = asked.clone();
    let asker = tokio::spawn(ask_when_wanted(
        wanted.clone(),
        TryNow::never(),
        None,
        Arc::new(crate::recovery::DeviceVisibility::new()),
        SessionCommandTimings {
            initial_recovery_backoff: Duration::from_millis(1),
            max_recovery_backoff: Duration::from_millis(5),
            attachment_fetch_timeout: Duration::from_secs(5),
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
        move || {
            let asked = counting.fetch_add(1, Ordering::AcqRel);
            async move {
                match asked {
                    // The first is not answered, and is asked again.
                    0 => Err(anyhow::anyhow!("not answered")),
                    1 => Ok(NewSessionAgent::NoAgent),
                    _ => Ok(NewSessionAgent::Agent(fable())),
                }
            }
        },
        move |agent| told.send(agent).is_ok(),
    ));
    // Reached: asked.
    wanted.notify_one();
    assert_eq!(heard.recv().await, Some(NewSessionAgent::NoAgent));
    assert_eq!(asked.load(Ordering::Acquire), 2);
    // The Models moved: asked again.
    wanted.notify_one();
    assert_eq!(heard.recv().await, Some(NewSessionAgent::Agent(fable())));
    asker.abort();
}

fn fable() -> shaman_protocol::AgentSelection {
    shaman_protocol::AgentSelection {
        provider: shaman_protocol::ProviderId::new("claude"),
        model: shaman_protocol::ModelId::new("claude-fable-5-2"),
        options: Vec::new(),
    }
}

/// A Server's refusal, in its own words.
fn refusal(message: &str) -> anyhow::Error {
    anyhow::Error::new(SessionError::new(
        SessionErrorCode::InvalidWorkspace,
        message.to_owned(),
    ))
}

#[tokio::test]
async fn what_the_landing_shows_is_not_asked_again_once_refused_until_it_is_wanted_again() {
    let wanted = Arc::new(Notify::new());
    let asked = Arc::new(AtomicU64::new(0));
    let (told, mut heard) = tokio::sync::mpsc::unbounded_channel::<()>();
    let counting = asked.clone();
    let asker = tokio::spawn(ask_when_wanted(
        wanted.clone(),
        TryNow::never(),
        None,
        Arc::new(crate::recovery::DeviceVisibility::new()),
        SessionCommandTimings {
            initial_recovery_backoff: Duration::from_millis(1),
            max_recovery_backoff: Duration::from_millis(1),
            attachment_fetch_timeout: Duration::from_secs(5),
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
        move || {
            let asked = counting.fetch_add(1, Ordering::AcqRel);
            async move {
                match asked {
                    // Lost, and so asked again; then refused, which answers.
                    0 => Err(anyhow::anyhow!("an answer that could not be read")),
                    1 => Err(refusal("No directory there")),
                    _ => Ok(()),
                }
            }
        },
        move |()| told.send(()).is_ok(),
    ));
    wanted.notify_one();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        asked.load(Ordering::Acquire),
        2,
        "asked again once lost, and not again once refused, however long"
    );
    assert!(heard.try_recv().is_err(), "a refusal hands nothing on");

    wanted.notify_one();
    assert_eq!(
        heard.recv().await,
        Some(()),
        "asked again once wanted again"
    );
    assert_eq!(asked.load(Ordering::Acquire), 3);
    asker.abort();
}

/// The paths the Remote `name` resolves for the Landings up.
fn landing_paths(listings: &Listings, name: &str) -> Vec<PathBuf> {
    listings
        .shared
        .lock()
        .remotes
        .iter()
        .find(|followed| followed.answered.name == name)
        .map(|followed| followed.landing_paths.lock().unwrap().clone())
        .unwrap_or_default()
}

#[test]
fn a_workspace_is_resolved_only_on_the_remote_the_landing_stands_at_and_only_while_it_is_up() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    listings.hold(remote("desk", Vec::new()));
    listings.hold(remote("lab", Vec::new()));
    let shaman = root().join("work").join("shaman");
    let assistant = root().join("work").join("home-assistant");

    let up = listings.landing_up();
    up.aim(Some(("desk", &shaman)));
    assert_eq!(
        landing_paths(&listings, "desk"),
        std::slice::from_ref(&shaman)
    );
    assert_eq!(landing_paths(&listings, "lab"), [] as [PathBuf; 0]);

    // The Landing moves to the lab: the desk resolves nothing more.
    up.aim(Some(("lab", &assistant)));
    assert_eq!(landing_paths(&listings, "desk"), [] as [PathBuf; 0]);
    assert_eq!(
        landing_paths(&listings, "lab"),
        std::slice::from_ref(&assistant)
    );

    // A second Landing goes; the first is still up.
    drop(listings.landing_up());
    assert_eq!(landing_paths(&listings, "lab"), [assistant]);

    drop(up);
    assert_eq!(
        landing_paths(&listings, "lab"),
        [] as [PathBuf; 0],
        "no Landing is up"
    );
}

#[test]
fn two_windows_landings_on_one_remote_each_have_their_own_workspace_resolved() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    listings.hold(remote("desk", Vec::new()));
    let shaman = root().join("work").join("shaman");
    let dotfiles = root().join("work").join("dotfiles");

    let (first, second) = (listings.landing_up(), listings.landing_up());
    first.aim(Some(("desk", &shaman)));
    second.aim(Some(("desk", &dotfiles)));
    assert_eq!(
        landing_paths(&listings, "desk"),
        [dotfiles.clone(), shaman.clone()]
    );

    drop(second);
    assert_eq!(
        landing_paths(&listings, "desk"),
        [shaman],
        "the first's stays"
    );
}

fn workspace_listing(run: u128, changes: u64, names: &[&str]) -> WorkspaceListing {
    WorkspaceListing {
        revision: serde_json::from_value(serde_json::json!({
            "run": format!("00000000-0000-0000-0000-{run:012}"),
            "changes": changes,
        }))
        .expect("a revision"),
        workspace_paths: WorkspacePaths::default(),
        workspaces: names
            .iter()
            .map(|name| Workspace::directory(root().join("work").join(name)))
            .collect(),
    }
}

fn workspace_names(answered: &Answered) -> Vec<String> {
    answered
        .workspaces
        .iter()
        .flatten()
        .map(|workspace| answered.paths.workspace_name(workspace))
        .collect()
}

#[test]
fn a_workspace_listing_older_than_the_one_held_never_replaces_it() {
    let mut desk = remote("desk", Vec::new());
    desk.take_workspaces(workspace_listing(1, 4, &["shaman"]), true);
    desk.take_workspaces(workspace_listing(1, 3, &["dotfiles"]), false);
    assert_eq!(workspace_names(&desk), ["shaman"], "asked for, and older");
    desk.take_workspaces(workspace_listing(1, 2, &["dotfiles"]), true);
    assert_eq!(workspace_names(&desk), ["shaman"], "pushed, and older");
    desk.take_workspaces(workspace_listing(1, 4, &["notes"]), false);
    assert_eq!(workspace_names(&desk), ["notes"], "as new");

    // Between runs the count says nothing: only the stream speaks for the
    // run the Server is in now.
    desk.take_workspaces(workspace_listing(2, 9, &["stale"]), false);
    assert_eq!(
        workspace_names(&desk),
        ["notes"],
        "asked for, of another run"
    );
    desk.take_workspaces(workspace_listing(2, 0, &["fresh"]), true);
    assert_eq!(workspace_names(&desk), ["fresh"], "pushed, of the run now");
}

#[test]
fn an_act_a_server_too_old_answers_with_a_bare_not_found_is_refused_as_it_being_too_old() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let desk = remote("desk", vec![session("Mine", "shaman", 1, NOW.0)]);
    let reference = reference(&desk.fingerprint, desk.sessions.as_ref().unwrap()[0].id());
    let mut not_found = http::Response::new(shaman_client::full_body(Vec::new()));
    *not_found.status_mut() = http::StatusCode::NOT_FOUND;
    listings.hold_over(
        desk,
        Arc::new(shaman_client::testing::ScriptedTransport::new(vec![Ok(
            not_found,
        )])),
    );

    let refused = runtime.block_on(listings.settle(&reference, true));

    assert_eq!(
        refused,
        Err(ActError::Refused {
            message: "That server is too old for this; update Shaman there".to_owned()
        })
    );
}

/// The banner stands over whichever screen asked, so what it says names the Server, where the phone
/// holds more than one.
#[test]
fn an_act_refused_for_one_side_too_old_for_the_other_names_the_server() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let behind = || {
        let body = serde_json::to_vec(&SessionError::new(
            SessionErrorCode::PairingServerBehind,
            "update Shaman here".to_owned(),
        ))
        .unwrap();
        let mut refused = http::Response::new(shaman_client::full_body(body));
        *refused.status_mut() = http::StatusCode::UPGRADE_REQUIRED;
        refused.headers_mut().insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        Arc::new(shaman_client::testing::ScriptedTransport::new(vec![Ok(
            refused,
        )]))
    };
    for (others, named) in [(vec![], "The server"), (vec!["lab"], "desk")] {
        let (listings, _directory) = listings(&runtime);
        let desk = remote("desk", vec![session("Mine", "shaman", 1, NOW.0)]);
        let reference = reference(&desk.fingerprint, desk.sessions.as_ref().unwrap()[0].id());
        listings.hold_over(desk, behind());
        for other in others {
            listings.hold_over(remote(other, Vec::new()), behind());
        }
        assert_eq!(
            runtime.block_on(listings.settle(&reference, true)),
            Err(ActError::Refused {
                message: format!(
                    "{named} runs a Shaman too old to work with this app: update Shaman there, \
                     and the pairing works again"
                )
            })
        );
    }
}

/// A command the Server refuses as sent by an app too old to have meant it is refused alone, in
/// the Server's own words, which name the side to update: it is no refusal of the pairing.
#[test]
fn an_act_a_server_refuses_as_from_an_app_too_old_for_it_is_refused_in_the_servers_words() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let desk = remote("desk", vec![session("Mine", "shaman", 1, NOW.0)]);
    let reference = reference(&desk.fingerprint, desk.sessions.as_ref().unwrap()[0].id());
    let message = "Update Shaman on this client to change this provider's approval posture.";
    let body = serde_json::to_vec(&SessionError::new(
        SessionErrorCode::ClientTooOld,
        message.to_owned(),
    ))
    .unwrap();
    let mut refused = http::Response::new(shaman_client::full_body(body));
    *refused.status_mut() = http::StatusCode::BAD_REQUEST;
    refused.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    refused.headers_mut().insert(
        shaman_protocol::SESSION_ERROR_CODE_HEADER,
        http::HeaderValue::from_static("client_too_old"),
    );
    listings.hold_over(
        desk,
        Arc::new(shaman_client::testing::ScriptedTransport::new(vec![Ok(
            refused,
        )])),
    );

    assert_eq!(
        runtime.block_on(listings.settle(&reference, true)),
        Err(ActError::Refused {
            message: message.to_owned()
        })
    );
}

#[test]
fn a_change_a_newer_servers_catalog_sent_is_passed_over_and_the_remote_said_newer_once() {
    use shaman_protocol::{
        SESSION_CATALOG_SNAPSHOT_EVENT, SESSION_CATALOG_UPDATED_EVENT, SessionCatalogRevision,
        SessionCatalogSnapshot,
    };

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    listings.hold(remote("desk", Vec::new()));
    let snapshot = SessionCatalogSnapshot {
        workspace_paths: Default::default(),
        revision: SessionCatalogRevision(2),
        session_ids: Vec::new(),
        checkout_states: Vec::new(),
    };
    let skipping = |revision: u64| {
        serde_json::json!({
            "revision": revision,
            "change": { "type": "session_mood_changed", "session_id": SessionId::new() },
        })
        .to_string()
    };
    let transport = Arc::new(shaman_client::testing::ScriptedTransport::new(vec![Ok(
        shaman_client::testing::open_stream_of(&[
            (
                SESSION_CATALOG_SNAPSHOT_EVENT,
                Some(2),
                serde_json::to_string(&snapshot).unwrap(),
            ),
            (SESSION_CATALOG_UPDATED_EVENT, Some(3), skipping(3)),
            (SESSION_CATALOG_UPDATED_EVENT, Some(4), skipping(4)),
        ]),
    )]));
    let commands = SessionCommands::new(transport.clone(), listings.shared.timings);
    let reach = Reach::new(
        runtime.handle().clone(),
        Duration::from_secs(1),
        Duration::from_secs(3),
        Network::default(),
    );
    let reader = runtime.spawn(follow_catalog(
        Arc::downgrade(&listings.shared),
        commands,
        reach,
        TryNow::never(),
        Arc::new(crate::recovery::DeviceVisibility::new()),
        None,
        Remote {
            name: "desk".to_owned(),
            fingerprint: "desk-key".to_owned(),
            generation: 0,
        },
        Wanted {
            listing: Arc::new(Notify::new()),
            agent: Arc::new(Notify::new()),
            resolution: Arc::new(Notify::new()),
        },
    ));

    let window = listings.notices().window();
    let mut notices = window.shown();
    let said = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), notices.wait_for(Option::is_some))
            .await
            .expect("said in time")
            .expect("the notices stand")
            .clone()
            .unwrap()
    });
    assert_eq!(
        said.words,
        "The server runs a newer Shaman; some things may not show"
    );
    window.seen(said.id);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(*notices.borrow(), None, "said once, for both");
    reader.abort();
}

#[test]
fn a_pairing_ended_is_ended_for_its_own_generation_alone() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (listings, _directory) = listings(&runtime);
    let held_as = |generation, status: shaman_protocol::RemoteStatus| {
        listings
            .shared
            .redeemer
            .change_remotes(|remotes| {
                remotes.clear();
                remotes.push(StoredRemote {
                    remote: shaman_protocol::Remote {
                        edit_revision: Default::default(),
                        name: "desk".to_owned(),
                        fingerprint: "desk-key".to_owned(),
                        ways: Vec::new(),
                        status,
                        icon: None,
                        capabilities: None,
                        posture_ceiling: None,
                        identity: None,
                        network_sharing: Default::default(),
                    },
                    server_pin: shaman_identity::Fingerprint::from_bytes([0x11; 32]),
                    answered: Vec::new(),
                    generation,
                    offer: None,
                    uncommitted: false,
                    direct_ways: Default::default(),
                });
                Ok(())
            })
            .unwrap_or_else(|_| panic!("hold the desk"));
    };
    let held = |generation| held_as(generation, shaman_protocol::RemoteStatus::Available);
    held(1);
    assert!(!listings.pairing_ended("desk-key"), "nothing refused it");

    listings.downgrade().pairing_ended("desk-key", 1);
    assert!(listings.pairing_ended("desk-key"), "while it is held still");
    held(2);
    assert!(
        !listings.pairing_ended("desk-key"),
        "paired again under the same key, nothing ended the new Pairing"
    );
    held_as(2, shaman_protocol::RemoteStatus::Revoked);
    assert!(
        listings.pairing_ended("desk-key"),
        "recorded as refusing this phone's key, though that is yet to be told"
    );
    listings
        .shared
        .redeemer
        .change_remotes(|remotes| {
            remotes.clear();
            Ok(())
        })
        .unwrap_or_else(|_| panic!("forget the desk"));
    listings.downgrade().pairing_ended("desk-key", 2);
    assert!(listings.pairing_ended("desk-key"), "and forgotten since");
}

#[test]
fn a_remotes_paths_are_named_by_its_spelling_only_once_it_has_said_how_it_spells_them_and_its_reach_said()
 {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let redeemer = Redeemer::new(
        directory.path(),
        shaman_pairing::PairingProtocol::CURRENT,
        Arc::new(shaman_pairing::GivenIdentity(
            shaman_pairing::IdentityMaterial::fresh(),
        )),
        shaman_pairing::RedeemerTimings::default(),
    )
    .unwrap();
    let listings = Listings::new(
        runtime.handle().clone(),
        redeemer,
        crate::relays::Relays::for_tests(directory.path(), runtime.handle()),
        SessionCommandTimings {
            initial_recovery_backoff: Duration::from_millis(1),
            max_recovery_backoff: Duration::from_millis(1),
            attachment_fetch_timeout: Duration::from_secs(1),
            session_silence_timeout: shaman_client::DEFAULT_SESSION_SILENCE_TIMEOUT,
        },
        Duration::from_millis(100),
        Duration::from_secs(3),
        crate::drafts::Drafts::default(),
        Arc::new(crate::recovery::DeviceVisibility::new()),
        crate::recovery::RecoveryTimings::default(),
    );
    let windows = WorkspacePaths {
        home: None,
        style: shaman_protocol::PathStyle::Windows,
        sidekick_workspace: None,
    };
    // Its paths a guess still, which the phone does not take for its own.
    let guessed = Answered {
        paths: windows.clone(),
        ..remote("desk", Vec::new())
    };
    listings.hold(guessed);
    let paired = listings.pairings().borrow().clone();
    assert_eq!(paired.0[0].paths, None);
    assert!(paired.0[0].answers);

    let heard = Answered {
        paths: windows.clone(),
        paths_heard: true,
        unreached: Some(crate::reach::Unreached::NoWay),
        ..remote("lab", Vec::new())
    };
    listings.hold(heard);
    let paired = listings.pairings().borrow().clone();
    let lab = paired.by_key("lab-key").expect("held");
    assert_eq!(lab.paths, Some(windows));
    assert!(!lab.answers, "it reads Unreachable");
}
