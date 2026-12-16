//! End-to-end session protocol tests running against a real server and provider.
//!
//! Each module below covers one area of the protocol; `support` holds the fixtures
//! shared between them.

use crate::support as server_support;
use crate::support::failing_provider as failing_provider_support;
use crate::support::provider as provider_support;

mod compactions;
mod context_breakdown;
mod context_fill;
mod continuations;
mod file_change_diffs;
mod hydration;
mod icons;
mod issue_links;
mod managed_client;
mod message_pictures;
mod model_catalog;
mod model_shares;
mod monitoring;
mod moves;
mod multi_provider;
mod paired_visuals;
mod peer_ceilings;
mod promotions;
mod prompt_cache;
mod prompts;
mod provider_enablement;
mod recent_workspace;
mod renames;
mod scheduled_compaction;
mod selection;
mod settlement;
mod skills;
mod status_messages;
mod stops;
mod storage;
mod streams;
mod subagent_tree;
mod subagents;
mod support;
mod titles;
mod tool_call_pictures;
mod turns;
mod usage;
mod usage_metrics;
mod viewed;
mod waiting_steers;
mod watch_outcomes;
mod working;
mod workspace_descriptions;
mod workspace_discovery;
mod workspace_icon_choice;
mod workspace_icons;
mod workspace_registry;
mod workspace_standing;

mod approval_posture;
mod approvals;
mod attachments;
mod broker;
mod questionnaires;
mod remote_delegation;
mod remote_subagents;
mod repositories;

mod worktree_branch_derivation;
mod worktree_navigation;

mod worktree_preparation;

mod worktree_recovery;
