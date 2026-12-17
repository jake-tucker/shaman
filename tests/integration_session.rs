mod support;

#[allow(dead_code)]
mod github {
    pub mod forge;
    pub mod issues;
    pub mod widget;
}

#[path = "session_integration/main.rs"]
mod session_integration;
mod session_protocol;
#[path = "visual_authoring_eval/main.rs"]
mod visual_authoring_eval;
mod visual_preview_smoke;
