// The provider suites use Unix scripts or installed CLIs on Unix.
#![cfg(unix)]

mod support;

mod broker_smoke;
#[path = "claude_integration/main.rs"]
mod claude_integration;
#[path = "codex_integration/main.rs"]
mod codex_integration;
#[path = "copilot_integration/main.rs"]
mod copilot_integration;
