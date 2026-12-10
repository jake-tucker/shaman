//! A Subagent tree spanning Workspaces and Servers, for the scenes and the tests that draw one (#971): headed by `P` on
//! this machine,
//!
//! - `R`, on the paired Remote `studio`, in the Workspace `ledger`, working, two Delegations queued behind its work;
//! - `C`, which `R` spawned on `studio`, in `R`'s Workspace;
//! - `L`, on this machine in the Workspace `api`;
//! - `U`, on `attic`, a Server this Client holds no Pairing with;
//! - `N`, on `studio`, whose Remote does not answer for it.

use std::path::PathBuf;

use shaman_protocol::{
    ActivityStatus, Outlook, Session, SessionId, SessionReference, SessionSnapshot, SessionStatus,
    SessionTimestamp, SubagentTreeEntry, SubagentTreeRevision, SubagentTreeSnapshot,
};

use crate::fixtures;

/// The Remote this machine is paired with, where `R` and `C` live.
pub(crate) fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

/// The key fingerprint `studio` is paired by.
pub(crate) const STUDIO_FP: &str = "studio-fp";
/// Where `R` and `C` work on `studio`, spelled as that Server spells it.
pub(crate) const LEDGER: &str = "/srv/ledger";

/// Where `U` works on `attic`, spelled as that Server, on another platform, spells it.
pub(crate) const ATTIC_BOXES: &str = r"D:\attic\boxes";

/// Where `L` works on this machine, beside the top-level Session's Workspace.
pub(crate) fn api() -> PathBuf {
    fixtures::workspace()
        .parent()
        .expect("the fixtures' Workspace has a parent")
        .join("api")
}

/// `entry` living on the Remote its Server names `origin`, keyed `{origin}-fp`, spawned by a Session on the Server
/// `parent_origin` names, where that is not the tree's own.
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

/// The tree, by its Sessions, and what its Server says of it.
pub(crate) struct Tree {
    pub(crate) p: Session,
    pub(crate) r: SessionId,
    #[cfg_attr(not(test), expect(dead_code, reason = "named by the tests alone"))]
    pub(crate) c: SessionId,
    pub(crate) l: SessionId,
    pub(crate) u: SessionId,
    #[cfg_attr(not(test), expect(dead_code, reason = "named by the tests alone"))]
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

    #[cfg(test)]
    pub(crate) fn c_ref(&self) -> SessionReference {
        SessionReference::new(studio(), self.c)
    }

    #[cfg(test)]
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
    #[cfg(test)]
    pub(crate) fn delegation_key(&self, subagent: SessionId) -> String {
        shaman_client_model::transcript::UnitKey::Subagent {
            row: self.delegation(subagent),
            session_id: subagent,
        }
        .to_string()
    }
}

/// The tree afresh, each of its Sessions new.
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
    let mut u_entry = on_remote(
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
    // Spelled as a Server on another platform spells it: this Client hears no spelling of attic's.
    u_entry.workspace_path = PathBuf::from(ATTIC_BOXES);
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

/// The Approval Posture `R` inherited from `P`.
pub(crate) fn r_posture() -> shaman_protocol::ApprovalPosture {
    shaman_protocol::ApprovalPosture::Claude {
        permission_mode: shaman_protocol::ClaudePermissionMode::AcceptEdits,
    }
}

/// `R`'s own Session, working on `studio` for the 20 seconds before `now`, spawned by `P` on this machine, two
/// Delegations queued behind its work and the posture it inherited read.
pub(crate) fn r_snapshot(tree: &Tree, now: SessionTimestamp) -> SessionSnapshot {
    let mut r = fixtures::session();
    r.id = tree.r;
    r.workspace = shaman_protocol::Workspace::directory(PathBuf::from(LEDGER));
    r.execution_directory = shaman_protocol::ExecutionDirectory {
        path: PathBuf::from(LEDGER),
    };
    r.remote_parent = Some(remote_parent("laptop", tree.p.id));
    r.checkout = Some(r_worktree());
    r.status = SessionStatus::Active;
    r.working_since = Some(SessionTimestamp(now.0.saturating_sub(20_000)));
    let mut snapshot = fixtures::snapshot(&r, "Survey the ledger");
    fixtures::still_working(&mut snapshot);
    snapshot.queued_delegations = 2;
    snapshot.session.approval_posture = Some(shaman_protocol::SessionApprovalPosture {
        value: r_posture(),
        pinned: false,
        application: shaman_protocol::ApprovalPostureApplication::Applied,
        clamped: false,
    });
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
        subagent_name: Some("Scout".to_owned()),
        ancestor_depth: 1,
        origin_max_depth: 4,
        origin_max_concurrent: 10,
        forge: Default::default(),
    }
}
