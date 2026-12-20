//! Only the local administration handle can perform these operations.
use shaman_client_model::relays::{Answer, Operation, Outcome, Request};
use shaman_managed_client::Administration;

pub(crate) async fn run(local: Administration, request: Request) -> Answer {
    let outcome = match request.operation {
        Operation::List => Outcome::List(local.list_relays().await.map_err(|e| e.to_string())),
        Operation::Add(address) => Outcome::Added(
            local
                .add_relay(address)
                .await
                .map(Box::new)
                .map_err(|e| e.to_string()),
        ),
        Operation::Remove(address, review) => Outcome::Removed(
            local
                .remove_reviewed_relay(&address, review)
                .await
                .map_err(|e| e.to_string()),
        ),
    };
    Answer {
        ticket: request.ticket,
        outcome,
    }
}
