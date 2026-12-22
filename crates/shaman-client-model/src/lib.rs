//! The model both Clients draw from, cut at what a terminal owns (ADR-0084):
//! it takes events and commands and returns transitions and readings, in its
//! own types, and a Client draws what a reading answers in its own way. It
//! names no terminal's cell, key event or style, no colour, no async
//! runtime, and nothing that finds or starts a Server. A command that acts on
//! a place on screen carries no place: the Client that drew the screen names
//! it beside the command.
//!
//! The readers in `shaman-client` hand their reader events defined here, so
//! the thin Client's core links this crate, and whatever it comes to depend
//! on becomes the phone's core's too: it depends on `shaman-protocol`, and on
//! `shaman-icons` for the glyphs every Client draws an Icon in, which the
//! phone's core links already.
//!
//! What has moved here so far: the events a Client is handed of its Servers,
//! which are the model's input; the [`client::ClientModel`] a Client holds of
//! them, with the Landing, how each Server stands, the open Session as it
//! lands, each Session view's disclosure of its Transcript with the live
//! outputs growing in it, and the listing the Sidebar draws with the asks that
//! keep it true; the listing of Sessions; the plan of a Transcript with its
//! units, their keys and each one's disclosure, and the rows a Client draws it
//! as, one a unit, each with a revision that moves when what the unit draws
//! from does; the command catalog, with the keys that reach each command in the
//! model's own chord; each composer's draft, with the things bound to spans of
//! its text and its Prompt history, which a Client edits key by key with a
//! caret of its own; what the reader asks of a Session — the Prompt on its way,
//! the Prompts it follows, the Prompts given back, the Provisional Session, a
//! Compaction, a Move — with the composer line that says what became of it; the
//! Agent Selection; which of the composer's modes holds the keys, and the
//! interrupt; completion filtering with the matching it ranks by; the live
//! Checkout State of each Worktree and how each Server names its paths, with
//! the words a Checkout State is said in ([`checkouts_and_paths`]), and the
//! header that names the open Session ([`header`]); and what names the asks the
//! runtime carries out for a Client about Attachments ([`attachments`]),
//! Workspaces ([`workspaces`]), a Session's context ([`context`]) and a
//! Server's metrics ([`metrics`]), so each answer reaches what asked for it.
//! Beside them, new here rather than moved: which side to update where a Server
//! is of another release, with the words each Client says it in
//! ([`another_release`]), what a Remote lets this side do there, with the words
//! it is said in ([`remote_access`]), the Peers of this machine's Server as a
//! Client lists, edits and removes them ([`paired_peers`]), why a promotion to
//! steer was refused ([`promotion`]), and the Remotes the Client's own Server
//! is paired with, with what each listing it pushes changed ([`remotes`]), and
//! which Server a Session another Server names lives on, as this Client reaches
//! it ([`pairings`]).
//!
//! What a Server says, and what a reader does to a Session or to where the
//! main view stands, comes in through one entrance,
//! [`client::ClientModel::apply`] ([`entrance`]), which takes an event and
//! says what to ask of a Server next.

pub mod access;
pub mod agent_selection;
pub mod announcements;
pub mod another_release;
pub mod approval;
pub mod attachments;
pub mod changes;
pub mod checkouts_and_paths;
pub mod chord;
pub mod client;
pub mod commands;
pub mod compaction;
pub mod completion;
pub mod connection;
pub mod connectivity;
pub mod context;
pub mod destination;
pub mod directory_browser;
pub mod discovery;
pub mod draft;
pub mod entrance;
pub mod events;
pub mod exchange;
pub mod figures;
pub mod file_diffs;
#[cfg(test)]
mod fixtures;
pub mod forge_guidance;
pub mod forge_media;
pub mod header;
pub mod icon_picker;
pub mod identity_copy;
pub mod identity_step;
pub mod integrations;
pub mod interactive;
pub mod invite;
pub use client::invite_ways;
pub mod issues;
pub mod keys;
pub mod landing;
mod landing_memory;
pub mod listing;
pub mod matching;
pub mod mermaid;
pub mod metrics;
pub mod model_mention;
pub mod model_picker;
pub mod moves;
pub mod network_sharing;
pub mod network_topology;
pub mod notice;
pub mod notifications;
pub mod paired_peers;
pub mod pairings;
pub mod palette;
pub mod pictures;
pub mod promotion;
pub mod provider_management;
pub mod providers;
pub mod pull_request_statuses;
pub mod pull_request_work;
pub mod questionnaire;
pub mod relays;
pub mod remote_access;
pub mod remote_edit;
pub mod remotes;
pub mod rename_dialog;
pub mod repository_address;
pub mod session;
pub mod settings;
pub mod sidebar;
pub mod status;
pub mod subagent_picker;
pub mod subagent_place;
pub mod subagent_tree;
pub mod submission;
pub mod text_binding;
pub mod transcript;
pub mod update;
pub mod view;
pub mod visuals;
pub mod working;
pub mod workspace_picker;
pub mod workspaces;
pub mod worktree_picker;
pub mod wsl;
