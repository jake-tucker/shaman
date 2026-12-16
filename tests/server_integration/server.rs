//! Spawning a Server as this suite does: as [`shaman::server`] spawns one, but
//! marked onboarded before any test attaches to it, as a Server whose user has
//! long since taken Onboarding is, so no test here meets the flow unasked. A
//! test that needs its Server as it comes, never onboarded — one of
//! Onboarding itself, or one watching everything a fresh Server writes —
//! spawns it through [`not_onboarded`] instead.
//!
//! Each launch is asked for as it is called, before it is polled, exactly as
//! the one it wraps is, so it follows the Channel's last Manual stop from
//! then; only once the Server has started is it marked.

pub use shaman::server::*;

/// Every way of spawning a Server, each leaving it as it comes: never
/// onboarded, and with nothing written on that account.
pub use shaman::server as not_onboarded;

use std::sync::Arc;

use shaman::{provider::ProviderRuntime, source_control::SourceControl};

/// The Server `launch` starts, marked onboarded once it has started.
fn onboarded(launch: impl ServerLaunch) -> impl ServerLaunch {
    async move {
        let server = launch.await?;
        crate::support::mark_onboarded(server.descriptor()).await;
        Ok(server)
    }
}

pub fn spawn(config: ServerConfig) -> impl ServerLaunch {
    onboarded(shaman::server::spawn_with_timings(
        config,
        ServerTimings::default().with_loopback_direct_ways(),
    ))
}

pub fn spawn_with_provider(
    config: ServerConfig,
    runtime: Arc<dyn ProviderRuntime>,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, std::slice::from_ref(&runtime));
    onboarded(shaman::server::spawn_with_provider_and_timings(
        config,
        runtime,
        ServerTimings::default().with_loopback_direct_ways(),
    ))
}

pub fn spawn_with_providers(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, &runtimes);
    onboarded(shaman::server::spawn_with_providers_and_timings(
        config,
        runtimes,
        ServerTimings::default().with_loopback_direct_ways(),
    ))
}

pub fn spawn_with_timings(config: ServerConfig, timings: ServerTimings) -> impl ServerLaunch {
    onboarded(shaman::server::spawn_with_timings(
        config,
        timings.with_loopback_direct_ways(),
    ))
}

pub fn spawn_with_provider_and_timings(
    config: ServerConfig,
    runtime: Arc<dyn ProviderRuntime>,
    timings: ServerTimings,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, std::slice::from_ref(&runtime));
    onboarded(shaman::server::spawn_with_provider_and_timings(
        config,
        runtime,
        timings.with_loopback_direct_ways(),
    ))
}

pub fn spawn_with_providers_and_timings(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
    timings: ServerTimings,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, &runtimes);
    onboarded(shaman::server::spawn_with_providers_and_timings(
        config,
        runtimes,
        timings.with_loopback_direct_ways(),
    ))
}

pub fn spawn_with_source_control(
    config: ServerConfig,
    runtimes: Vec<Arc<dyn ProviderRuntime>>,
    timings: ServerTimings,
    source_control: Arc<dyn SourceControl>,
) -> impl ServerLaunch {
    let config = crate::support::seed_enabled_providers(config, &runtimes);
    onboarded(shaman::server::spawn_with_source_control(
        config,
        runtimes,
        timings.with_loopback_direct_ways(),
        source_control,
    ))
}
