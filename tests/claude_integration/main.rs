#![cfg(unix)]

//! End-to-end tests for the Claude provider, driven by scripted stand-in binaries.
//!
//! Each module below covers one area of the integration; `support` holds the scripted CLI shared
//! between them.

use crate::support as server_support;
use crate::support::provider as provider_support;
use crate::support::scripted_binary as scripted_binary_support;

mod activity;
mod actual_models;
mod approvals;
mod availability;
mod broker;
mod compactions;
mod context_breakdown;
mod context_fill;
mod continuations;
mod errands;
mod interruption;
mod model_shares;
mod models;
mod monitoring;
mod promoted_prompt;
mod prompt_cache;
mod respawn;
mod resume;
mod skills;
mod steering;
mod subagent_steers;
mod subagents;
mod support;
mod turns;
mod waiting_steer;

mod questionnaires;
mod queued_prompt_at_stop;
