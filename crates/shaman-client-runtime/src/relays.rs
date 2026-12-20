//! Only the local administration handle can perform these operations.
use shaman_client_model::relays::{Answer, Request};
use shaman_managed_client::Administration;
use shaman_protocol::{Relay, RelayListing, RelayRemoval, RelayReview};

pub async fn list(local: &Administration) -> Result<RelayListing, String> {
    local.list_relays().await.map_err(|e| e.to_string())
}
pub async fn add(local: &Administration, address: String) -> Result<Relay, String> {
    local.add_relay(address).await.map_err(|e| e.to_string())
}
pub async fn remove(
    local: &Administration,
    address: &str,
    review: RelayReview,
) -> Result<RelayRemoval, String> {
    local
        .remove_reviewed_relay(address, review)
        .await
        .map_err(|e| e.to_string())
}
pub(crate) async fn run(local: Administration, request: Request) -> Answer {
    match request {
        Request::List => Answer::List(list(&local).await),
        Request::Add(address) => Answer::Added(add(&local, address).await.map(|r| r.address)),
        Request::Remove(address, review) => Answer::Removed(remove(&local, &address, review).await),
    }
}
