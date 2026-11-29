#![cfg(unix)]

//! End-to-end tests for the Copilot provider, driven by scripted stand-in binaries.
//!
//! Each module below covers one area of the integration; `support` holds the scripted CLI shared
//! between them.

use crate::support as server_support;
use crate::support::provider as provider_support;
use crate::support::scripted_binary as scripted_binary_support;

mod activity;
mod approvals;
mod availability;
mod broker;
mod compactions;
mod context_breakdown;
mod context_fill;
mod errands;
mod fusion_routes;
mod fusion_tiers;
mod interruption;
mod late_steer;
mod model_shares;
mod models;
mod monitoring;
mod promoted_prompt;
mod prompt_cache;
mod reroutes;
mod resume;
mod routing_tiers;
mod skills;
mod steering;
mod subagent_resumes;
mod subagent_steers;
mod subagents;
mod support;
mod turns;
mod waiting_steer;

mod questionnaires;
mod queued_prompt_at_stop;
