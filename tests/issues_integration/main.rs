//! GitHub Issues (ADR-0110) against the fake GitHub (`support::fake_github`):
//! which Issue Scopes a Workspace's remotes derive, how issues are listed
//! across them, read whole, written with GitHub's silent failures caught,
//! and offered templates — and that an issue outside every Workspace is read
//! with credentials lent and never written.

use crate::github::issues as fixture;

mod detail;
mod listing;
mod paired;
mod scopes;
mod templates;
mod writes;
