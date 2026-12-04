//! What an update's apply helper asks of the Channel's Server as it hands over from one version to the next
//! (ADR-0100): the running Server asked to stop as one being replaced, recording no Manual stop, so its Clients follow
//! and a Keeper launches nothing of its own; and the next Server launched in the environment the helper hands it.
//!
//! The helper takes the Channel's election itself the moment the old Server lets it go, and holds it across what it
//! replaces, so what is here only asks and launches: it neither waits for the election to come free nor takes it.

use anyhow::{Context, Result, bail};
use uuid::Uuid;

use crate::{
    ManagedClientConfig,
    lifecycle::{self, RegistrationInspection},
    protocol::{Health, ServerShutdown, ShutdownReason},
};

pub use crate::launcher::LaunchedServer;

/// What came of asking the Channel's Server to stop for an update to replace it.
#[derive(Debug)]
pub enum ReplacementStop {
    /// The Server was asked, and is stopping.
    Asked(Box<Health>),
    /// No Server answered for the Channel.
    NoneRunning,
}

/// Asks the Channel's Server `instance` to stop as one being replaced, answering once it has accepted; it lets the
/// Channel's election go as it finishes stopping. A Server other than `instance` standing is refused, as is any
/// answer but acceptance: nothing is to be replaced then.
pub async fn ask_replacement_stop(
    config: &ManagedClientConfig,
    instance: Uuid,
) -> Result<ReplacementStop> {
    let registration = match lifecycle::inspect_registration(config).await? {
        RegistrationInspection::Live(registration) => registration,
        RegistrationInspection::Missing
        | RegistrationInspection::Stale(_)
        | RegistrationInspection::Unreachable(_) => return Ok(ReplacementStop::NoneRunning),
    };
    if registration.health.instance_id != instance {
        bail!(
            "another Shaman server ({}) stands for the channel in place of the one being updated",
            registration.health.instance_id
        );
    }
    let response = tokio::time::timeout(
        config.stop_timeout,
        crate::loopback_http_client()
            .post(format!(
                "{}/v1/server/stop",
                registration.descriptor.base_url
            ))
            .bearer_auth(&registration.descriptor.token)
            .json(&ServerShutdown {
                instance_id: instance,
                reason: ShutdownReason::Replacement,
            })
            .send(),
    )
    .await
    .context("the server did not answer the request to stop in time")?
    .context("ask the server to stop")?;
    response
        .error_for_status()
        .context("the server refused to stop")?;
    Ok(ReplacementStop::Asked(Box::new(registration.health)))
}

/// Launches the Channel's Server detached, as any Client launches one, and answers it without waiting for it to be
/// ready. It is held to any Manual stop recorded from now on.
pub fn launch_server(config: &ManagedClientConfig) -> Result<LaunchedServer> {
    let last_stop = config.runtime.last_stop().ok();
    crate::launcher::spawn_detached(config, last_stop, &[])
}
