mod support;

mod github {
    pub mod forge;
    pub mod git_actions;
    pub mod issues;
    pub mod widget;
}

mod fake_github_harness;
#[path = "forge_integration/main.rs"]
mod forge_integration;
#[path = "git_actions_integration/main.rs"]
mod git_actions_integration;
#[path = "issues_integration/main.rs"]
mod issues_integration;
mod pull_request_checkout;
mod source_control;
