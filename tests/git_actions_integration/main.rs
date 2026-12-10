//! Stacked git actions and the copy written for them (ADR-0109), through a
//! whole Server: real Git with real hooks, a fake GitHub and Provider
//! doubles.

mod actions;
mod copy;
pub(crate) mod fixture;
mod paired;
mod safety;
