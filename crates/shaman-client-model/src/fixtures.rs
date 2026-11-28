//! What the model's own tests stand a Session in, with no Server: a Session
//! as its Server would first answer with it, rooted per platform.

use std::path::Path;

use shaman_protocol::{Session, SessionRevision, SessionSnapshot, Workspace};

/// Where the Sessions the tests make work, an absolute path on every
/// platform.
pub(crate) fn root() -> &'static Path {
    Path::new(if cfg!(windows) { r"C:\work" } else { "/work" })
}

/// A Session with nothing in it yet, at its first revision.
pub(crate) fn snapshot() -> SessionSnapshot {
    SessionSnapshot {
        title: String::new(),
        icon: None,
        session: Session::for_tests(Workspace::directory(root().to_path_buf())),
        revision: SessionRevision::INITIAL,
        prompts: Vec::new(),
        turns: Vec::new(),
        messages: Vec::new(),
        activities: Vec::new(),
        transcript: Vec::new(),
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: SessionRevision(0),
        watches: Vec::new(),
        attachments: Vec::new(),
        waiting_on_subagents: None,
        current_model: None,
    }
}
