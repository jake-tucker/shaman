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
    pub(crate) snapshot: SubagentTreeSnapshot,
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
}

pub(crate) fn tree() -> Tree {
    let p = fixtures::session();
    let (r, c, l, u, n) = (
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
        snapshot,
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
    let mut p_snapshot = fixtures::snapshot(&tree.p, "Balance the books");
    p_snapshot.session.status = SessionStatus::Active;
    hand_attached(&mut rt, p_ref.clone(), p_snapshot);
    hand_tree(&mut rt, p_ref, tree);
    let _ = asked(&mut replies);
    (rt, replies)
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
    r.status = SessionStatus::Active;
    r.working_since = Some(SessionTimestamp(crate::testing::NOW - 20_000));
    let mut snapshot = fixtures::snapshot(&r, "Survey the ledger");
    fixtures::still_working(&mut snapshot);
    snapshot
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
