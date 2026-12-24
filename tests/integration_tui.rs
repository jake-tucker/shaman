mod support;

#[allow(dead_code)]
mod github {
    pub mod forge;
    pub mod git_actions;
}

#[path = "tui_served/main.rs"]
mod tui_served;
