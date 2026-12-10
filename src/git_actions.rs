//! What a Server does for a stacked git action beside the Git of it: the copy
//! its commit and pull request are written with, and the account kept of it
//! for whoever follows it, its hooks' output cleaned of what no reader should
//! be shown. The Server runs the actions themselves (`server::git_actions`).

mod copy;
mod log;
mod output;

pub(crate) use copy::{CHANGE_BUDGET, CopyWriter};
pub(crate) use log::{ActionLog, Follower};
pub(crate) use output::Secrets;
