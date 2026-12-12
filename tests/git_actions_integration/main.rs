//! Stacked git actions and the copy written for them (ADR-0109), through a
//! whole Server: real Git with real hooks, a fake GitHub and Provider
//! doubles.

use crate::github::git_actions as fixture;

mod actions;
mod copy;
mod paired;
mod safety;
