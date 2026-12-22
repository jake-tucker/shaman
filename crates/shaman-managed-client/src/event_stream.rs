//! Authenticated SSE transport and strict ordered protocol decoding.

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use shaman_client::sse::{Event, EventStreamError, Eventsource};
use tokio::sync::mpsc;

use crate::protocol::{
    MODEL_CATALOG_EVENT, ModelCatalog, ONBOARDED_EVENT, RELAYS_EVENT, RelayListing,
    RuntimeDescriptor, SERVER_SHUTDOWN_EVENT, SERVING_DIRECT_ADDRESSES_EVENT,
    SERVING_LISTENER_EVENT, SETTINGS_SNAPSHOT_EVENT, ServerShutdown, ServingListener,
    SettingsSnapshot, ShutdownReason,
};

use super::ManagedEvent;

pub(super) async fn open(
    http: &reqwest::Client,
    descriptor: &RuntimeDescriptor,
    app: bool,
) -> reqwest::Result<reqwest::Response> {
    let mut request = http.get(format!("{}/v1/events", descriptor.base_url));
    if app {
        request = request.header(crate::protocol::APP_EVENTS_HEADER, "1");
    }
    request
        .bearer_auth(&descriptor.token)
        .send()
        .await?
        .error_for_status()
}

pub(super) enum StreamOutcome {
    Disconnected,
    ManualShutdown,
    Replacement { instance_id: uuid::Uuid },
    ReceiverClosed,
}

pub(super) async fn consume(
    response: reqwest::Response,
    events: &mpsc::Sender<ManagedEvent>,
    expected_instance_id: uuid::Uuid,
) -> Result<StreamOutcome> {
    let mut sequence = 0_u64;
    let mut stream = response.bytes_stream().eventsource();
    while let Some(next) = stream.next().await {
        let event = match next {
            Ok(event) => event,
            Err(EventStreamError::Transport(_)) => return Ok(StreamOutcome::Disconnected),
            Err(error) => bail!("server event stream failed: {error}"),
        };
        sequence += 1;
        if !event.id.is_empty() && event.id != format!("{expected_instance_id}/{sequence}") {
            // Recover through the ordinary attach path. No partial update
            // after a gap is allowed to reach the model.
            return Ok(StreamOutcome::Disconnected);
        }
        let managed_event = decode_event(event, expected_instance_id)?;
        if let ManagedEvent::ServerShutdown(shutdown) = &managed_event
            && shutdown.reason == ShutdownReason::Replacement
        {
            return Ok(StreamOutcome::Replacement {
                instance_id: shutdown.instance_id,
            });
        }
        let manual_shutdown = matches!(managed_event, ManagedEvent::ServerShutdown(_));
        if events.send(managed_event).await.is_err() {
            return Ok(StreamOutcome::ReceiverClosed);
        }
        if manual_shutdown {
            return Ok(StreamOutcome::ManualShutdown);
        }
    }
    Ok(StreamOutcome::Disconnected)
}

fn decode_event(event: Event, expected_instance_id: uuid::Uuid) -> Result<ManagedEvent> {
    match event.event.as_str() {
        SETTINGS_SNAPSHOT_EVENT => {
            let snapshot: SettingsSnapshot =
                serde_json::from_str(&event.data).context("decode settings snapshot")?;
            Ok(ManagedEvent::SettingsSnapshot(snapshot))
        }
        MODEL_CATALOG_EVENT => {
            let catalog: ModelCatalog =
                serde_json::from_str(&event.data).context("decode Model Catalog")?;
            Ok(ManagedEvent::ModelCatalog(catalog))
        }
        RELAYS_EVENT => {
            let listing: RelayListing =
                serde_json::from_str(&event.data).context("decode Relays")?;
            Ok(ManagedEvent::Relays(listing))
        }
        SERVING_LISTENER_EVENT => {
            let ServingListener { listener, running } =
                serde_json::from_str(&event.data).context("decode the Serving listener's state")?;
            Ok(ManagedEvent::ServingListener(listener, running))
        }
        SERVING_DIRECT_ADDRESSES_EVENT => {
            let addresses = serde_json::from_str(&event.data)
                .context("decode the Serving listener's direct addresses")?;
            Ok(ManagedEvent::ServingDirectAddresses(addresses))
        }
        crate::protocol::interactive_pairing::INTERACTIVE_BUSY_EVENT => Ok(
            ManagedEvent::InteractiveBusy(serde_json::from_str(&event.data)?),
        ),
        crate::protocol::INVITE_STANDING_EVENT => {
            let standing: crate::protocol::InviteStanding =
                serde_json::from_str(&event.data).context("decode how an Invite stands")?;
            Ok(ManagedEvent::InviteStanding(standing))
        }
        crate::protocol::PAIR_BACK_EVENT => {
            let offers: crate::protocol::PairBackOffers =
                serde_json::from_str(&event.data).context("decode offers to pair back")?;
            Ok(ManagedEvent::PairBack(offers))
        }
        crate::protocol::REMOTES_EVENT => {
            let remotes: Vec<crate::protocol::Remote> =
                serde_json::from_str(&event.data).context("decode Remotes")?;
            Ok(ManagedEvent::Remotes(remotes))
        }
        crate::protocol::LANDING_MEMORY_EVENT => {
            let memory: crate::protocol::LandingMemory =
                serde_json::from_str(&event.data).context("decode what the landing remembers")?;
            Ok(ManagedEvent::LandingMemory(Box::new(memory)))
        }
        crate::protocol::PEERS_EVENT => {
            let peers: Vec<crate::protocol::Peer> =
                serde_json::from_str(&event.data).context("decode Peers")?;
            Ok(ManagedEvent::Peers(peers))
        }
        crate::protocol::OWN_KEY_EVENT => {
            let fingerprint: String =
                serde_json::from_str(&event.data).context("decode the server's own key")?;
            Ok(ManagedEvent::OwnFingerprint(fingerprint))
        }
        crate::protocol::IDENTITY_STANDING_EVENT => {
            let standing: crate::protocol::IdentityStanding = serde_json::from_str(&event.data)
                .context("decode how the server's identity key stands")?;
            Ok(ManagedEvent::IdentityStanding(standing))
        }
        ONBOARDED_EVENT => {
            let onboarded: bool = serde_json::from_str(&event.data)
                .context("decode whether the server has been onboarded")?;
            Ok(ManagedEvent::Onboarded(onboarded))
        }
        crate::protocol::update::UPDATE_STATUS_EVENT => {
            let snapshot: crate::protocol::update::UpdateSnapshot =
                serde_json::from_str(&event.data).context("decode how the updater stands")?;
            Ok(ManagedEvent::UpdateStatus(Box::new(snapshot)))
        }
        crate::protocol::wsl::WSL_STATUS_EVENT => {
            let snapshot: crate::protocol::wsl::WslSnapshot =
                serde_json::from_str(&event.data).context("decode WSL snapshot")?;
            Ok(ManagedEvent::WslStatus(Box::new(snapshot)))
        }
        SERVER_SHUTDOWN_EVENT => {
            let shutdown: ServerShutdown =
                serde_json::from_str(&event.data).context("decode server shutdown intent")?;
            if shutdown.instance_id != expected_instance_id {
                bail!("shutdown intent came from an unexpected server instance");
            }
            Ok(ManagedEvent::ServerShutdown(shutdown))
        }
        name => bail!("server sent unknown event type '{name}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_gap_or_a_different_run_requires_a_new_snapshot_before_more_events() {
        let run = uuid::Uuid::new_v4();
        for unexpected in [
            format!("{run}/3"),
            format!("{run}/1"),
            format!("{}/2", uuid::Uuid::new_v4()),
        ] {
            let name = crate::protocol::interactive_pairing::INTERACTIVE_BUSY_EVENT;
            let body = format!(
                "id: {run}/1\nevent: {name}\ndata: true\n\n: keep-alive\n\nid: {unexpected}\nevent: {name}\ndata: false\n\n"
            );
            let response = reqwest::Response::from(http::Response::new(body));
            let (events, mut received) = mpsc::channel(2);
            assert!(matches!(
                consume(response, &events, run).await.unwrap(),
                StreamOutcome::Disconnected
            ));
            assert!(matches!(
                received.try_recv(),
                Ok(ManagedEvent::InteractiveBusy(true))
            ));
            assert!(received.try_recv().is_err());
        }
    }
}
