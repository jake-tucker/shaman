//! The Channel's directories and files, which the Server shares with its
//! Clients from `shaman-managed-client`, and the private-file helpers the
//! Server writes beneath them with.

#[cfg(windows)]
pub(crate) use shaman_private_files::CurrentWindowsUser;
pub(crate) use shaman_private_files::{
    protect_current_user_directory, protect_current_user_file, replace_private_file,
    replace_private_file_at_once,
};

pub use shaman_managed_client::channel::{IdentityStoreChoice, LastStop, RuntimeConfig};
pub(crate) use shaman_managed_client::{
    channel::{open_election_lock, publish_runtime_file, record_stop},
    loopback_http_client,
};

/// Whether this build is a release build as it ships: neither a debug build
/// nor one Cargo runs — `cargo run`, `cargo test`, `cargo nextest run` — each
/// of which keeps its secrets in files and warns of nothing, so no test or
/// development build asks the platform credential store of the machine it
/// runs on for anything.
pub(crate) fn this_build_ships() -> bool {
    !cfg!(debug_assertions) && std::env::var_os("CARGO_MANIFEST_DIR").is_none()
}
