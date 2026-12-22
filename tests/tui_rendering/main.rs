//! Headless rendering and input tests driven through the production TUI renderer.
//!
//! Each module below covers one area of the interface; `support` holds the fixtures
//! and rendering helpers shared between them.

use crate::support::deadlines;
use crate::support::failing_provider as failing_provider_support;

mod another_release;
mod approval_posture;
mod approvals;
mod aside;
mod aside_neighbours;
mod attachment_previews;
mod collapsed_paste;
mod commands;
mod composer;
mod composer_lifecycle;
mod connecting;
mod content_width;
mod context;
mod directory_browser;
mod finding_machines;
mod icon_picker;
mod identity;
mod image_paste;
mod integrations;
mod interactive_pairing;
mod interventions;
mod issue_references;
mod issues;
mod issues_served;
mod landing_apart;
mod landing_notice;
mod landing_on_remotes_served;
mod limited_remotes;
mod mermaid;
mod metrics;
mod model_options;
mod model_picker;
mod monitoring;
mod moves;
mod newer_server;
mod onboarding;
mod paired_peers;
mod pairing_back;
mod prompt_cache;
mod prompts;
mod prompts_at_a_stop;
mod provider_capabilities;
mod provider_management;
mod provisional_session;
mod pull_requests;
mod pull_requests_served;
mod reading_presses;
mod reasoning_cycle;
mod relay_login_needed;
mod relay_pairing;
mod relays;
mod renames;
mod serving;
mod session_header;
mod session_picker;
mod settings_panel;
mod shell;
mod sidebar;
mod sidekick;
mod sidekick_subagents;
mod subagent_picker;
mod subagent_places;
mod subagent_view;
mod subagent_wait;
mod support;
mod theme;
mod transcript;
mod transcript_attachments;
mod update;
mod visual_previews;
mod waiting_steers;
mod workspace_description;
mod workspace_paths;
mod workspace_picker;

mod questionnaires;

mod selection;

mod worktrees;
mod wsl;

mod unreachable;
