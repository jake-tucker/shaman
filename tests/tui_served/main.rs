//! The TUI end to end, over a Server in process: each test here starts one. What the TUI draws and does by itself is
//! tested in `crates/shaman-tui/tests/tui_local`, which builds without the Server.

mod issues;
mod landing_on_remotes;
mod pull_requests;
mod sessions;
