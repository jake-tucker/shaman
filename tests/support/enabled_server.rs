//! Spawning a test Server with its explicitly hosted Provider(s) enabled unless
//! a Config Document already exists. Built-in Native Providers default to
//! disabled so first-run onboarding lets users choose them; integration tests
//! exercising post-setup behavior (turns, approvals, compactions, skills, etc.)
//! use this wrapper instead of `shaman::server` directly.

pub use shaman::server::*;

use std::{sync::Arc, time::Duration};

use shaman::{provider::ProviderRuntime, source_control::SourceControl};

fn test_default_timings() -> ServerTimings {
    ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        ..ServerTimings::default()
    }
}

pub fn spawn_with_provider(
    config: ServerConfig,
    runtime: Arc<dyn ProviderRuntime>,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, std::slice::from_ref(&runtime));
    shaman::server::spawn_with_provider_and_timings(config, runtime, test_default_timings())
}

pub fn spawn_with_providers(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, &runtimes);
    shaman::server::spawn_with_providers_and_timings(config, runtimes, test_default_timings())
}

pub fn spawn_with_provider_and_timings(
    config: ServerConfig,
    runtime: Arc<dyn ProviderRuntime>,
    timings: ServerTimings,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, std::slice::from_ref(&runtime));
    shaman::server::spawn_with_provider_and_timings(config, runtime, timings)
}

pub fn spawn_with_providers_and_timings(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
    timings: ServerTimings,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, &runtimes);
    shaman::server::spawn_with_providers_and_timings(config, runtimes, timings)
}

pub fn spawn_with_source_control(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
    timings: ServerTimings,
    source_control: Arc<dyn SourceControl>,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, &runtimes);
    shaman::server::spawn_with_source_control(config, runtimes, timings, source_control)
}
