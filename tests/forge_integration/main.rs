//! The Forge layer (ADR-0109) against the fake GitHub
//! (`support::fake_github`) and the fake `gh` (`support::test_stub`): which
//! credential speaks for the user on a host, how `gh` is run, how a host's
//! rate limits are kept to, how reads are revalidated, batched and kept, how
//! its images are proxied, and what of it crosses a Pairing. `composite` leads
//! one piece of work through all of it, issues and git actions too, across two
//! paired Servers.

use crate::github::forge as fixture;

mod batching;
mod broker;
mod broker_attacks;
mod broker_remotes;
mod composer_references;
mod composite;
mod conditional;
mod credentials;
mod gh;
mod hosts;
mod last_good;
mod media;
mod paired;
mod pull_requests;
mod rate_limits;
mod server;
mod watches;
