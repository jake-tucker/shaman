//! The Channel's directories and files, which the Server shares with its
//! Clients from `shaman-managed-client`, and the private-file helpers the
//! Server writes beneath them with.

#[cfg(windows)]
pub(crate) use shaman_private_files::CurrentWindowsUser;
pub(crate) use shaman_private_files::{
    protect_current_user_directory, protect_current_user_file, replace_private_file,
};

pub use shaman_managed_client::channel::{IdentityStoreChoice, LastStop, RuntimeConfig};
pub(crate) use shaman_managed_client::{
    channel::{open_election_lock, publish_runtime_file, record_stop},
    loopback_http_client,
};
