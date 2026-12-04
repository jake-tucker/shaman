//! Headless tests for a tree whose Subagents work in other Workspaces and on
//! other Servers (#971, spec #958 E2–E6): how the Aside, a delegation's
//! Transcript row, the band, the Subagent bar, the Subagent Picker and an OS
//! Notification present and open them, the Outlook staying on the tree's
//! heading Origin throughout.
//!
//! The tree, headed by `P` on this machine:
//!
//! - `R`, on the paired Remote `studio`, in the Workspace `ledger`, working;
//! - `C`, which `R` spawned on `studio`, in `R`'s Workspace;
//! - `L`, on this machine in the Workspace `api`;
//! - `U`, on `attic`, a Server this Client holds no Pairing with;
//! - `N`, on `studio`, whose Remote does not answer for it.

use std::path::PathBuf;

use rune::Runtime;
use shaman_client_model::events::{ManagedEvent, SubagentTreeEvent};
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    ActivityStatus, Outlook, RemoteStatus, Session, SessionId, SessionReference, SessionSnapshot,
    SessionStatus, SessionTimestamp, SubagentTreeEntry, SubagentTreeRevision, SubagentTreeSnapshot,
};

use crate::fixtures;
use crate::testing::{Opened, Opening, asked, hand, land, press, running, server};
use crate::window::Window;

fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

/// Where `R` and `C` work on `studio`, spelled as that Server spells it.
const LEDGER: &str = "/srv/ledger";

/// Where `L` works on this machine, beside the top-level Session's Workspace.
fn api() -> PathBuf {
    fixtures::workspace()
        .parent()
        .expect("the fixtures' Workspace has a parent")
        .join("api")
}

fn on_remote(
    mut entry: SubagentTreeEntry,
    origin: &str,
    parent_origin: Option<&str>,
) -> SubagentTreeEntry {
    entry.origin = Some(origin.to_owned());
    entry.origin_fingerprint = Some(format!("{origin}-fp"));
    entry.parent_origin = parent_origin.map(ToOwned::to_owned);
    entry
}

pub(crate) struct Tree {
    pub(crate) p: Session,
    pub(crate) r: SessionId,
    pub(crate) c: SessionId,
    pub(crate) l: SessionId,
    pub(crate) u: SessionId,
    pub(crate) n: SessionId,
    /// A Subagent `P` spawned where it works, which the tree does not hold.
    pub(crate) s: SessionId,
    pub(crate) snapshot: SubagentTreeSnapshot,
    /// The Activity of `P`'s delegation to each Subagent it spawned, by that Subagent's Session.
    delegations: Vec<(SessionId, shaman_protocol::ActivityId)>,
}

impl Tree {
    pub(crate) fn p_ref(&self) -> SessionReference {
        SessionReference::new(Outlook::Local, self.p.id)
    }

    pub(crate) fn r_ref(&self) -> SessionReference {
        SessionReference::new(studio(), self.r)
    }

    pub(crate) fn c_ref(&self) -> SessionReference {
        SessionReference::new(studio(), self.c)
    }

    pub(crate) fn l_ref(&self) -> SessionReference {
        SessionReference::new(Outlook::Local, self.l)
    }

    /// The Activity of `P`'s delegation to `subagent`.
    pub(crate) fn delegation(&self, subagent: SessionId) -> shaman_protocol::ActivityId {
        self.delegations
            .iter()
            .find(|(session, _)| *session == subagent)
            .map(|(_, activity)| *activity)
            .expect("P delegated to it")
    }

    /// The key of `P`'s Transcript row for its delegation to `subagent`.
    pub(crate) fn delegation_key(&self, subagent: SessionId) -> String {
        shaman_client_model::transcript::UnitKey::Subagent {
            row: self.delegation(subagent),
            session_id: subagent,
        }
        .to_string()
    }
}

pub(crate) fn tree() -> Tree {
    let p = fixtures::session();
    let (r, c, l, u, n, s) = (
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
        SessionId::new(),
    );
    let entry = |id, parent, order, name: &str, title: &str, status| {
        fixtures::tree_entry(
            id,
            parent,
            order,
            name,
            title,
            status,
            Some("claude-sonnet-4-6"),
        )
    };
    let mut r_entry = on_remote(
        entry(
            r,
            p.id,
            0,
            "Scout",
            "Survey the ledger",
            ActivityStatus::Active,
        ),
        "studio",
        None,
    );
    r_entry.workspace_path = PathBuf::from(LEDGER);
    r_entry.workspace_icon = Some("md-book_open_variant".to_owned());
    r_entry.queued_delegations = 2;
    let mut c_entry = on_remote(
        entry(
            c,
            r,
            0,
            "Tracer",
            "Trace the entries",
            ActivityStatus::Active,
        ),
        "studio",
        Some("studio"),
    );
    c_entry.workspace_path = PathBuf::from(LEDGER);
    let mut l_entry = entry(
        l,
        p.id,
        1,
        "Builder",
        "Build the api",
        ActivityStatus::Completed,
    );
    l_entry.workspace_path = api();
    let u_entry = on_remote(
        entry(
            u,
            p.id,
            2,
            "Archivist",
            "Dust the attic",
            ActivityStatus::Active,
        ),
        "attic",
        None,
    );
    let mut n_entry = on_remote(
        entry(n, p.id, 3, "Mute", "", ActivityStatus::Active),
        "studio",
        None,
    );
    n_entry.unanswered = true;
    n_entry.workspace_path = PathBuf::from(LEDGER);
    let snapshot = SubagentTreeSnapshot {
        revision: SubagentTreeRevision::INITIAL,
        top_level: fixtures::tree_top_level(
            &p,
            "Balance the books",
            Some("claude"),
            Some(ActivityStatus::Active),
        ),
        subagents: vec![r_entry, c_entry, l_entry, u_entry, n_entry],
    };
    Tree {
        p,
        r,
        c,
        l,
        u,
        n,
        s,
        snapshot,
        delegations: [r, l, u, s]
            .into_iter()
            .map(|session| (session, shaman_protocol::ActivityId::new()))
            .collect(),
    }
}

pub(crate) fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

pub(crate) fn hand_attached(
    rt: &mut Runtime<Window>,
    reference: SessionReference,
    snapshot: SessionSnapshot,
) {
    hand(
        rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot),
        },
    );
    settle(rt);
}

pub(crate) fn hand_tree(rt: &mut Runtime<Window>, through: SessionReference, tree: &Tree) {
    hand(
        rt,
        RuntimeEvent::SubagentTree {
            through,
            event: SubagentTreeEvent::Snapshot(tree.snapshot.clone()),
        },
    );
    settle(rt);
}

/// A window paired with `studio`, with `P` open and its tree in hand.
pub(crate) fn opened_on_p(tree: &Tree) -> (Runtime<Window>, Replies<crate::run::Desktop>) {
    let Opened { mut rt, .. } = Opening::new().open();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "studio-fp",
            RemoteStatus::Available,
        )])),
    );
    let p_ref = tree.p_ref();
    rt.update({
        let p_ref = p_ref.clone();
        move |window, _| window.open_session(p_ref)
    });
    hand_attached(&mut rt, p_ref.clone(), p_snapshot(tree));
    hand_tree(&mut rt, p_ref, tree);
    let _ = asked(&mut replies);
    (rt, replies)
}

/// `P`'s own Session, working, its Turn's delegations to `R`, `L` and `U` among its rows, each stamped with where its
/// Subagent was spawned; and to `S`, a Subagent spawned where `P` works, whose row names no place.
pub(crate) fn p_snapshot(tree: &Tree) -> SessionSnapshot {
    let mut snapshot = fixtures::snapshot(&tree.p, "Balance the books");
    snapshot.session.status = SessionStatus::Active;
    let (turn, _) = fixtures::still_working(&mut snapshot);
    for delegation in delegations(tree, turn) {
        fixtures::act(&mut snapshot, delegation);
    }
    snapshot
}

/// The delegations `P`'s Turn `turn` made, in the order it made them: to `R`, `L`, `U` and `S`.
fn delegations(tree: &Tree, turn: shaman_protocol::TurnId) -> Vec<shaman_protocol::Activity> {
    let delegation =
        |session_id, name, description, origin: Option<&str>, workspace: Option<PathBuf>| {
            let mut activity = fixtures::subagent_activity(
                turn,
                session_id,
                name,
                description,
                ActivityStatus::Active,
                Some("claude-sonnet-4-6"),
                true,
            );
            if let shaman_protocol::Activity::Subagent {
                id,
                origin: stamped_origin,
                origin_fingerprint,
                workspace_path,
                ..
            } = &mut activity
            {
                *id = tree.delegation(session_id);
                *stamped_origin = origin.map(ToOwned::to_owned);
                *origin_fingerprint = origin.map(|origin| format!("{origin}-fp"));
                *workspace_path = workspace;
            }
            activity
        };
    vec![
        delegation(
            tree.r,
            "Scout",
            "Survey the ledger",
            Some("studio"),
            Some(PathBuf::from(LEDGER)),
        ),
        delegation(tree.l, "Builder", "Build the api", None, Some(api())),
        delegation(tree.u, "Archivist", "Dust the attic", Some("attic"), None),
        delegation(tree.s, "Helper", "Tidy up", None, None),
    ]
}

/// `R`'s own Session, working on `studio`, spawned by `P` on this machine.
pub(crate) fn r_snapshot(tree: &Tree) -> SessionSnapshot {
    let mut r = fixtures::session();
    r.id = tree.r;
    r.workspace = shaman_protocol::Workspace::directory(PathBuf::from(LEDGER));
    r.execution_directory = shaman_protocol::ExecutionDirectory {
        path: PathBuf::from(LEDGER),
    };
    r.remote_parent = Some(remote_parent("laptop", tree.p.id));
    r.checkout = Some(r_worktree());
    r.status = SessionStatus::Active;
    r.working_since = Some(SessionTimestamp(crate::testing::NOW - 20_000));
    let mut snapshot = fixtures::snapshot(&r, "Survey the ledger");
    fixtures::still_working(&mut snapshot);
    snapshot
}

/// The linked Worktree `R` works in on `studio`.
pub(crate) fn r_worktree() -> shaman_protocol::CheckoutAssociation {
    fixtures::worktree(PathBuf::from(LEDGER), shaman_protocol::CheckoutKind::Linked)
}

/// What `studio` keeps of the Peer `peer_name` that spawned a Subagent there
/// from its Session `parent`.
pub(crate) fn remote_parent(peer_name: &str, parent: SessionId) -> shaman_protocol::RemoteParent {
    shaman_protocol::RemoteParent {
        peer_fingerprint: format!("{peer_name}-fp"),
        peer_name: peer_name.to_owned(),
        parent_session_id: parent,
        root_session_id: parent,
        delegator_name: None,
        ancestor_depth: 1,
        origin_max_depth: 4,
        origin_max_concurrent: 10,
    }
}

pub(crate) fn attaches(replies: &mut Replies<crate::run::Desktop>) -> Vec<SessionReference> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(
                RuntimeRequest::Attach(session) | RuntimeRequest::ViewAndAttach(session),
            ) => Some(session),
            _ => None,
        })
        .collect()
}

#[test]
fn opening_a_remote_subagent_from_the_aside_keeps_the_outlook_on_the_trees_origin() {
    let tree = tree();
    let (mut rt, mut replies) = opened_on_p(&tree);

    press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
    settle(&mut rt);

    assert_eq!(rt.state.model.outlook(), &Outlook::Local);
    assert_eq!(rt.state.model.open().route(), Some(&tree.r_ref()));
    assert_eq!(attaches(&mut replies), vec![tree.r_ref()]);

    hand_attached(&mut rt, tree.r_ref(), r_snapshot(&tree));
    assert_eq!(rt.state.model.outlook(), &Outlook::Local);
    assert_eq!(rt.state.model.open().reference(), Some(&tree.r_ref()));
    assert_eq!(
        rt.state.model.sidebar_highlight(),
        Some(tree.p_ref()),
        "the Sidebar stays on P"
    );

    // Back walks to P, on this machine, where the Outlook already faces.
    press(&mut rt, crate::subagent::SUBAGENT_BAR_BACK_KEY);
    assert_eq!(rt.state.model.outlook(), &Outlook::Local);
    assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));
}

mod aside {
    use shaman_protocol::{Outlook, SessionReference};

    use super::*;
    use crate::aside::{detail_key, entry_key, place_key, stop_key};
    use crate::testing::{element, find, text_of, within};

    fn texts_within(rt: &Runtime<Window>, key: &str) -> Vec<String> {
        within(rt, key)
            .into_iter()
            .filter_map(|element| element.text)
            .collect()
    }

    #[test]
    fn an_entry_working_elsewhere_than_its_spawner_names_where_on_a_line_of_its_own() {
        let tree = tree();
        let (rt, _replies) = opened_on_p(&tree);

        // R lives on studio, in another Workspace than P: its Remote and Workspace, each beside its Icon.
        let r = tree.r_ref();
        assert_eq!(text_of(&rt, &format!("{}-remote", place_key(&r))), "studio");
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", place_key(&r))),
            "ledger"
        );
        let r_place = texts_within(&rt, &place_key(&r));
        assert!(
            r_place.contains(&shaman_icons::MONITOR.to_string())
                && r_place.contains(
                    &shaman_icons::glyph("md-book_open_variant")
                        .unwrap()
                        .to_string()
                ),
            "the Remote's and the Workspace's Icons stand beside their names: {r_place:?}"
        );
        // Its place stands between its Title and its detail line.
        let title = element(&rt, &format!("{}-title", entry_key(&r))).rect;
        let place = element(&rt, &place_key(&r)).rect;
        let detail = element(&rt, &detail_key(&r)).rect;
        assert!(title[1] < place[1] && place[1] < detail[1]);
        // Its detail line names its Agent and Model alone, no Provider.
        assert_eq!(
            text_of(&rt, &detail_key(&r)).lines().next(),
            Some("Scout · claude-sonnet-4-6")
        );

        // C works where R, its spawner, does: two lines.
        assert!(find(&rt, &place_key(&tree.c_ref())).is_none());

        // L works on this machine in another Workspace: its Workspace alone.
        let l = tree.l_ref();
        assert!(find(&rt, &format!("{}-remote", place_key(&l))).is_none());
        assert_eq!(text_of(&rt, &format!("{}-workspace", place_key(&l))), "api");
    }

    #[test]
    fn the_top_level_entry_names_its_own_workspace_only_where_the_tree_spans_places() {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        let p = tree.p_ref();
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", place_key(&p))),
            "work"
        );

        // A tree all in one place names none.
        let mut alike = super::tree();
        alike.snapshot.top_level.session_id = tree.p.id;
        alike
            .snapshot
            .subagents
            .retain(|entry| entry.origin.is_none());
        for entry in &mut alike.snapshot.subagents {
            entry.workspace_path = fixtures::workspace();
        }
        hand_tree(&mut rt, p.clone(), &alike);
        assert!(find(&rt, &place_key(&p)).is_none());
    }

    #[test]
    fn an_entry_on_an_unpaired_server_says_so_and_neither_opens_nor_stops() {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        // A Server this Client holds no Pairing with is named as the tree's Server names it.
        let u = SessionReference::new(Outlook::Local, tree.u);
        assert_eq!(
            text_of(&rt, &detail_key(&u)).lines().next(),
            Some("Archivist · not paired with attic")
        );
        let row = element(&rt, &entry_key(&u));
        assert_ne!(row.role, "button", "it opens nothing");
        assert!(find(&rt, &stop_key(&u)).is_none(), "nor stops");
        assert_eq!(text_of(&rt, &format!("{}-remote", place_key(&u))), "attic");

        press(&mut rt, &entry_key(&u));
        assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));
    }

    #[test]
    fn an_entry_whose_remote_does_not_answer_is_dimmed_keeps_its_place_and_neither_opens_nor_stops()
    {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        let n = SessionReference::new(studio(), tree.n);
        assert_eq!(text_of(&rt, &detail_key(&n)), "Mute · not answering");
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", place_key(&n))),
            "ledger",
            "its last-known place stays"
        );
        let row = element(&rt, &entry_key(&n));
        assert_ne!(row.role, "button");
        assert!(row.opacity < 1.0, "dimmed");
        assert!(find(&rt, &stop_key(&n)).is_none());
        // R, working and reachable on studio, stops.
        assert!(find(&rt, &stop_key(&tree.r_ref())).is_some());

        press(&mut rt, &entry_key(&n));
        assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));
    }
}

mod transcript {
    use super::*;
    use crate::testing::{element, said_by, text_of};
    use crate::transcript::{line_key, text_key};

    #[test]
    fn a_delegation_names_where_its_subagent_was_spawned_where_that_differs() {
        let tree = tree();
        let (rt, _replies) = opened_on_p(&tree);
        let said = |subagent| text_of(&rt, &text_key(&tree.delegation_key(subagent)));

        assert_eq!(said(tree.r), "Scout · studio › ledger: Survey the ledger");
        assert_eq!(said(tree.l), "Builder · api: Build the api");
        assert_eq!(said(tree.u), "Archivist · attic: Dust the attic");
        assert_eq!(
            said(tree.s),
            "Helper: Tidy up",
            "spawned where P works, it names nowhere"
        );
        assert!(
            said_by(&rt, &line_key(&tree.delegation_key(tree.r)))
                .is_some_and(|line| line.contains("studio › ledger")),
            "the place is said in the row's own words too"
        );
    }

    #[test]
    fn a_delegation_opens_its_subagent_where_this_client_reaches_it_and_not_where_it_does_not() {
        let tree = tree();
        let (mut rt, mut replies) = opened_on_p(&tree);

        let role = |rt: &Runtime<Window>, subagent| {
            element(rt, &line_key(&tree.delegation_key(subagent))).role
        };
        assert_eq!(role(&rt, tree.r), "button");
        assert_ne!(
            role(&rt, tree.u),
            "button",
            "a row on an unpaired server opens nothing"
        );
        press(&mut rt, &tree.delegation_key(tree.u));
        assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));

        // The Pairing with studio ends: R's row, drawn already, is drawn again as one that opens nothing.
        land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
        settle(&mut rt);
        assert_ne!(role(&rt, tree.r), "button");
        land(
            &mut rt,
            server(ManagedEvent::Remotes(vec![fixtures::remote(
                "studio",
                "studio-fp",
                RemoteStatus::Available,
            )])),
        );
        settle(&mut rt);
        assert_eq!(role(&rt, tree.r), "button");

        press(&mut rt, &tree.delegation_key(tree.r));
        assert_eq!(rt.state.model.open().route(), Some(&tree.r_ref()));
        assert_eq!(rt.state.model.outlook(), &Outlook::Local);
        assert_eq!(attaches(&mut replies), vec![tree.r_ref()]);
    }
}

mod band_and_bar {
    use rune::{Key, KeyEvent, Mods};
    use shaman_protocol::{
        ApprovalPosture, ApprovalPostureApplication, ClaudePermissionMode, SessionApprovalPosture,
    };

    use super::*;
    use crate::subagent::{
        SUBAGENT_BAR_BACK_KEY, SUBAGENT_BAR_KEY, SUBAGENT_BAR_NAME_KEY, SUBAGENT_BAR_POSTURE_KEY,
        SUBAGENT_BAR_STANDING_KEY, SUBAGENT_BAR_STOP_KEY, SUBAGENT_BAR_SUBAGENTS_KEY,
    };
    use crate::testing::{element, find, text_of};
    use crate::unreachable::UNREACHABLE_LINE_TEXT_KEY;

    fn left(rt: &Runtime<Window>, key: &str) -> f32 {
        element(rt, key).rect[0]
    }

    fn in_order(rt: &Runtime<Window>, keys: &[&str]) {
        for pair in keys.windows(2) {
            assert!(
                left(rt, pair[0]) < left(rt, pair[1]),
                "{} before {}",
                pair[0],
                pair[1]
            );
        }
    }

    /// `R` opened from P's tree, its branch read by studio.
    fn r_open(tree: &Tree) -> (Runtime<Window>, Replies<crate::run::Desktop>) {
        let (mut rt, mut replies) = opened_on_p(tree);
        press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
        rt.update(|window, _| {
            fixtures::reads_branch(window, &studio(), &r_worktree(), "ledger-audit");
        });
        let mut snapshot = r_snapshot(tree);
        snapshot.queued_delegations = 2;
        snapshot.session.approval_posture = Some(SessionApprovalPosture {
            value: ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits,
            },
            pinned: false,
            application: ApprovalPostureApplication::Applied,
        });
        hand_attached(&mut rt, tree.r_ref(), snapshot);
        let _ = asked(&mut replies);
        (rt, replies)
    }

    #[test]
    fn the_band_follows_a_subagents_trail_with_where_it_works_and_its_branch() {
        let tree = tree();
        let (rt, _replies) = r_open(&tree);

        assert_eq!(text_of(&rt, "band-trail-0"), "Balance the books");
        assert_eq!(text_of(&rt, "band-title"), "Survey the ledger");
        assert_eq!(text_of(&rt, "band-remote"), "studio");
        assert_eq!(text_of(&rt, "band-workspace"), "ledger");
        assert_eq!(
            text_of(&rt, "band-checkout-state"),
            "ledger-audit (worktree)"
        );
        assert!(find(&rt, "band-unreachable").is_none());
        in_order(
            &rt,
            &[
                "band-trail-0",
                "band-title",
                "band-remote",
                "band-workspace",
                "band-checkout",
            ],
        );
    }

    #[test]
    fn the_subagent_bar_keeps_its_place_out_reads_its_posture_and_counts_what_is_queued() {
        let tree = tree();
        let (rt, _replies) = r_open(&tree);

        assert_eq!(text_of(&rt, SUBAGENT_BAR_NAME_KEY), "Scout");
        let standing = text_of(&rt, SUBAGENT_BAR_STANDING_KEY);
        assert!(
            standing.starts_with("Working · ") && standing.ends_with(" · 2 queued"),
            "standing: {standing:?}"
        );
        assert_eq!(
            text_of(&rt, SUBAGENT_BAR_POSTURE_KEY),
            shaman_client_model::model_picker::posture_plain_words(&ApprovalPosture::Claude {
                permission_mode: ClaudePermissionMode::AcceptEdits,
            })
        );
        let posture = element(&rt, SUBAGENT_BAR_POSTURE_KEY);
        assert_ne!(posture.role, "button", "the inherited posture is only read");
        let bar_texts: Vec<String> = crate::testing::within(&rt, SUBAGENT_BAR_KEY)
            .into_iter()
            .filter_map(|element| element.text)
            .collect();
        assert!(
            !bar_texts
                .iter()
                .any(|text| text.contains("ledger") || text.contains("studio")),
            "the bar names no place: {bar_texts:?}"
        );
        assert!(find(&rt, SUBAGENT_BAR_STOP_KEY).is_some());
        assert!(find(&rt, SUBAGENT_BAR_BACK_KEY).is_some());
    }

    #[test]
    fn while_its_remote_does_not_answer_the_band_says_so_and_the_bar_stills() {
        let tree = tree();
        let (mut rt, _replies) = r_open(&tree);
        rt.update(|window, _| fixtures::mark_unreachable(window, studio()));
        hand(&mut rt, RuntimeEvent::GraceElapsed(studio()));
        settle(&mut rt);

        assert_eq!(text_of(&rt, "band-unreachable"), "unreachable");
        in_order(&rt, &["band-remote", "band-unreachable", "band-workspace"]);
        assert!(
            text_of(&rt, UNREACHABLE_LINE_TEXT_KEY).starts_with("studio"),
            "the banner stands above the bar"
        );
        assert_eq!(
            text_of(&rt, SUBAGENT_BAR_STANDING_KEY),
            "Working · 2 queued",
            "its timer stops"
        );
        assert!(
            rt.accessibility_tree()
                .nodes
                .iter()
                .find(|(_, node)| node.author_id() == Some(SUBAGENT_BAR_STOP_KEY))
                .is_some_and(|(_, node)| node.is_disabled()),
            "Stop stands disabled"
        );
        // P, on this machine, stays live: the Outlook and the Sidebar's row are this machine's.
        assert_eq!(rt.state.model.outlook(), &Outlook::Local);
    }

    #[test]
    fn a_subagents_interventions_are_hidden_while_its_remote_does_not_answer() {
        let tree = tree();
        let (mut rt, mut replies) = opened_on_p(&tree);
        press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
        let mut snapshot = r_snapshot(&tree);
        let turn = snapshot.turns[0].id;
        fixtures::pending_approval(
            &mut snapshot,
            turn,
            shaman_protocol::ApprovalSubject::Command {
                command: "cargo test".to_owned(),
                cwd: None,
                actions: Vec::new(),
            },
            None,
            None,
        );
        hand_attached(&mut rt, tree.r_ref(), snapshot);
        rt.update(|window, _| {
            window.present_intervention_if_unblocked();
        });
        settle(&mut rt);
        let _ = asked(&mut replies);
        assert!(find(&rt, crate::approval::APPROVAL_PANEL_KEY).is_some());

        rt.update(|window, _| fixtures::mark_unreachable(window, studio()));
        hand(&mut rt, RuntimeEvent::GraceElapsed(studio()));
        settle(&mut rt);
        assert!(
            find(&rt, crate::approval::APPROVAL_PANEL_KEY).is_none(),
            "its Approval waits unseen while studio does not answer"
        );
        assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
    }

    #[test]
    fn a_peer_owned_subagent_opened_directly_says_whose_it_is_and_offers_no_way_back() {
        let tree = tree();
        let Opened { mut rt, .. } = Opening::new().open();
        let mut replies = running(&mut rt);
        // On the Server serving it, studio's own window, R is a Session of this machine's.
        let here = SessionReference::new(Outlook::Local, tree.r);
        rt.update({
            let here = here.clone();
            move |window, _| window.open_tree_entry(here)
        });
        let mut snapshot = r_snapshot(&tree);
        snapshot.session.checkout = None;
        hand_attached(&mut rt, here.clone(), snapshot);
        let _ = asked(&mut replies);

        assert_eq!(text_of(&rt, "band-from-peer"), "from laptop");
        let crumb = element(&rt, "band-from-peer");
        assert_ne!(crumb.role, "button", "the crumb opens nothing");
        assert!(find(&rt, "band-trail-0").is_none());
        in_order(&rt, &["band-from-peer", "band-title", "band-workspace"]);

        assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
        assert_eq!(text_of(&rt, SUBAGENT_BAR_NAME_KEY), "Subagent");
        assert!(text_of(&rt, SUBAGENT_BAR_STANDING_KEY).starts_with("Working"));
        assert!(find(&rt, SUBAGENT_BAR_STOP_KEY).is_some());
        assert!(find(&rt, SUBAGENT_BAR_BACK_KEY).is_none(), "no Back");
        assert!(find(&rt, SUBAGENT_BAR_SUBAGENTS_KEY).is_none());
        assert!(find(&rt, "composer").is_none());

        // Esc goes nowhere.
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        settle(&mut rt);
        assert_eq!(rt.state.model.open().route(), Some(&here));
    }
}

mod picker {
    use shaman_client_model::entrance::ClientTransition;

    use super::*;
    use crate::subagent::{picker_place_key, picker_row_key, picker_stop_key};
    use crate::testing::{element, find, said_by, text_of, within};

    fn picker_on_p(tree: &Tree) -> (Runtime<Window>, Replies<crate::run::Desktop>) {
        let (mut rt, replies) = opened_on_p(tree);
        rt.update(|window, _| {
            window.open_subagent_picker();
        });
        settle(&mut rt);
        (rt, replies)
    }

    #[test]
    fn the_picker_names_where_an_entry_works_where_it_differs_from_its_spawner() {
        let tree = tree();
        let (rt, _replies) = picker_on_p(&tree);

        let r = tree.r_ref();
        assert_eq!(
            text_of(&rt, &format!("{}-remote", picker_place_key(&r))),
            "studio"
        );
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", picker_place_key(&r))),
            "ledger"
        );
        let icons: Vec<String> = within(&rt, &picker_place_key(&r))
            .into_iter()
            .filter_map(|element| element.text)
            .collect();
        assert!(
            icons.contains(&shaman_icons::MONITOR.to_string())
                && icons.contains(
                    &shaman_icons::glyph("md-book_open_variant")
                        .unwrap()
                        .to_string()
                ),
            "the Remote's and the Workspace's Icons stand beside their names: {icons:?}"
        );
        assert!(
            element(&rt, &picker_row_key(&r))
                .label
                .is_some_and(|label| label.contains("studio · ledger")),
            "its place is said too"
        );
        // C, beneath R, works where R does.
        assert!(find(&rt, &picker_row_key(&tree.c_ref())).is_some());
        assert!(find(&rt, &picker_place_key(&tree.c_ref())).is_none());
    }

    #[test]
    fn the_picker_stops_a_reachable_remote_subagent_on_its_own_server() {
        let tree = tree();
        let (mut rt, mut replies) = picker_on_p(&tree);
        press(&mut rt, &picker_stop_key(&tree.r_ref()));
        let interrupts: Vec<SessionReference> = asked(&mut replies)
            .into_iter()
            .filter_map(|ask| match ask {
                Ask::Model(ClientTransition::InterruptSession { session }) => Some(session),
                _ => None,
            })
            .collect();
        assert_eq!(interrupts, vec![tree.r_ref()]);
    }

    #[test]
    fn the_picker_says_an_unpaired_entry_cannot_be_reached_and_leaves_out_one_not_answering() {
        let tree = tree();
        let (mut rt, _replies) = picker_on_p(&tree);
        let u = SessionReference::new(Outlook::Remote("attic".to_owned()), tree.u);
        let row = picker_row_key(&u);
        assert!(
            said_by(&rt, &row).is_some_and(|said| said.contains("not paired with attic")),
            "{:?}",
            said_by(&rt, &row)
        );
        assert!(
            find(&rt, &picker_stop_key(&u)).is_none(),
            "nothing stops it"
        );
        press(&mut rt, &row);
        assert_eq!(
            rt.state.model.open().route(),
            Some(&tree.p_ref()),
            "nor opens it"
        );

        let n = SessionReference::new(studio(), tree.n);
        assert!(
            find(&rt, &picker_row_key(&n)).is_none(),
            "a Subagent whose Remote does not answer is left out"
        );
    }
}
