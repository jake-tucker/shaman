mod support;

#[allow(dead_code)]
mod github {
    pub mod forge;
    pub mod git_actions;
}

mod transcript_perf;
#[path = "tui_rendering/main.rs"]
mod tui_rendering;
