//! Only the local administration handle can perform these operations.
use shaman_client_model::relays::{Answer, Operation, Outcome, Request};
use shaman_managed_client::Administration;

pub(crate) async fn run(local: Administration, request: Request) -> Answer {
    let outcome = match request.operation {
        Operation::Login {
            address,
            afresh,
            revision,
        } => {
            let result = local
                .reviewed_relay_login(
                    &address,
                    afresh,
                    Some(shaman_protocol::RelayLoginReview {
                        instance: request.ticket.instance,
                        revision,
                    }),
                )
                .await;
            let problem = result
                .as_ref()
                .err()
                .and_then(|e| {
                    e.chain()
                        .find_map(|cause| cause.downcast_ref::<shaman_protocol::SessionError>())
                })
                .and_then(|e| e.identity_problem.clone());
            // Reconcile even a lost PUT reply, without repeating the mutation.
            let refreshed = local.list_relays().await.ok();
            Outcome::Login(Box::new(shaman_client_model::relays::LoginAnswer {
                address,
                problem,
                refreshed,
                result: result.map(|lead| lead.standing).map_err(|e| e.to_string()),
            }))
        }
        Operation::Follow(address, _) => {
            let result = local
                .follow_relay_login(&address)
                .await
                .map_err(|e| e.to_string());
            let refreshed = local.list_relays().await.ok();
            Outcome::Followed { result, refreshed }
        }
        Operation::List => Outcome::List(local.list_relays().await.map_err(|e| e.to_string())),
        Operation::Add(address) => {
            let result = local
                .add_relay(address)
                .await
                .map(Box::new)
                .map_err(|e| e.to_string());
            Outcome::Added(result, local.list_relays().await.ok())
        }
        Operation::Serve(review) => {
            let result = local
                .reviewed_relay_serve_through(&review.address, review.on, Some(review.listing))
                .await
                .map(Box::new)
                .map_err(|e| e.to_string());
            Outcome::Served(result, local.list_relays().await.ok())
        }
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
