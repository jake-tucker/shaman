//! The ACP Registry, and the ACP Providers installed from it (ADR-0091).
//!
//! The ACP Registry is a public catalog of ACP Providers. Shaman reads it lazily, only when
//! the user browses or refreshes it, or installs or updates from it, and keeps what it read
//! for five minutes in `acp-registry-cache.json`. The catalog hides the ACP adapters of the
//! Native Providers, which Shaman hosts itself, and the ACP Registry's compatibility aliases;
//! an entry no channel runs on this machine is kept, marked unsupported, and a quarantined one
//! is kept, with why.
//!
//! A Provider is installed through one channel, `binary` preferred over `npx` over `uvx`
//! unless the user names one, and every later update keeps to the channel it was installed
//! through unless the user names another. A `binary` install is downloaded over HTTPS,
//! verified against the SHA-256 the ACP Registry publishes where it publishes one, and
//! unpacked in pure Rust through a staging directory into `acp-providers/<id>/<version>/`; an
//! `npx` or `uvx` install records the pinned package the toolchain runs. Either is recorded in
//! `acp-providers.json` and offered to the [`ProviderRegistry`](super::ProviderRegistry) from
//! the Registry source.
//!
//! An update installs the new version beside the old and offers it in the old one's place;
//! the provider registry retires the old runtime, and the old version is swept once nothing
//! runs from it, as is whatever an interrupted install left, each time a retired runtime is
//! let go and as the Server starts. Uninstalling is refused while a Session of the Provider is
//! Working, and otherwise forgets its record and removes every version nothing runs from.

mod fetch;
mod http;
mod installs;
mod manifest;
mod service;
pub(crate) mod unpack;

#[cfg(test)]
mod tests;

pub use fetch::RegistryUnreachable;
pub(crate) use manifest::{Entry, Manifest, Platform};
pub use service::{AcpInstalls, AcpRegistryAccess, InstallRefusal, ToolchainLookup, Updated};
pub use unpack::UnpackFailure;
