/// The marker `src/main.rs` gives Shaman's binary, so a unit test starting a Server
/// in process identifies the library test binary without hashing the whole of it.
#[cfg(test)]
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__shaman"))]
#[cfg_attr(not(target_os = "macos"), unsafe(link_section = ".shaman"))]
static BUILD_ID: [u8; 32] = shaman_build_id::generate!();

mod attachments;
mod broker;
pub mod broker_stdio;
/// The updater's compile-time seal `build.rs` decides by, held to its rules by the library's tests.
#[cfg(test)]
#[path = "../build/seal.rs"]
mod build_seal;
mod change_count;
pub mod cli;
mod clock;
mod errands;
mod file_diffs;
pub mod forge;
mod git_actions;
mod identity_admin;
#[cfg(windows)]
pub mod interrupt;
pub mod issues;
mod lan_discovery;
pub mod logging;
pub mod login_start;
mod memories;
mod model_catalog;
pub mod open_files;
mod outbound_tls;
pub mod paths;
mod pictures;
pub mod preview_browser;
pub mod pricing;
mod process_tree;
pub mod program;
pub mod provider;
mod redaction;
mod relays;
mod route_table;
mod runtime;
mod secret_store;
pub mod server;
mod serving;
mod session_projection;
mod sessions;
pub mod settings;
mod sidekick;
mod skill_catalog;
pub mod source_control;
mod storage;
pub mod tailscale;
pub mod updater;
pub mod visual_preview;
pub mod wsl;
pub mod wsl_helpers;

// For the process-isolated `outbound_tls_system` test alone: on macOS and Windows a test
// cannot put a CA in the operating system's trust store without touching the machine's,
// so it trusts its own besides. Nothing in Shaman trusts roots of its own.
#[doc(hidden)]
pub use outbound_tls::platform_tls_config_trusting;
pub use runtime::{IdentityStoreChoice, LastStop, RuntimeConfig};
use shaman_client::relay_said;
pub use shaman_managed_client::{self as managed_client, build_identity};
use shaman_pairing as pairing;
pub use shaman_protocol as protocol;
pub use shaman_protocol::{approval, questionnaire};
use shaman_text::{ansi, shown_text};
pub use shaman_tui as tui;
