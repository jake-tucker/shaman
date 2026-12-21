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

/// The model accepts the local snapshot before dispatching one independent
/// request per standing login. The server enforces its per-relay answer budget.
pub(crate) async fn discover(
    local: Administration,
    address: Option<String>,
) -> shaman_client_model::discovery::Answer {
    use shaman_client_model::discovery::Answer;
    use shaman_protocol::{RelayMachines, RelayMachinesAnswer};
    let Some(address) = address else {
        return local
            .list_relays()
            .await
            .map_or(Answer::Offline, |list| Answer::Listing((&list).into()));
    };
    Answer::Report(
        local
            .list_relay_machines(&address)
            .await
            .unwrap_or_else(|_| RelayMachines {
                address,
                answer: RelayMachinesAnswer::Unreachable {
                    message: "Couldn’t search this relay".into(),
                },
            }),
    )
}

#[cfg(test)]
mod discovery_tests {
    use super::discover;
    use axum::{Json, Router, routing::get};
    use shaman_client_model::discovery::{Answer, ConnectRequest, FoundMachines};
    use shaman_managed_client::ManagedClient;
    use shaman_protocol::{Relay, RelayListing, RelayMachines, RelayMachinesAnswer, RelayState};
    use tokio::time::{Duration, timeout};

    #[tokio::test]
    async fn each_login_runs_independently_and_a_late_timeout_cannot_reopen_a_search() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (_feed, local) = ManagedClient::fed_reaching(&base, 4);
        let listing = RelayListing {
            instance: uuid::Uuid::nil(),
            revision: 1,
            relays: ["slow", "fast", "missing", "failed"]
                .into_iter()
                .map(|a| Relay {
                    address: a.into(),
                    state: if a == "missing" {
                        RelayState::LoginNeeded
                    } else {
                        RelayState::LoggedIn
                    },
                    account: None,
                    login: None,
                    serve_through: false,
                    unreachable: None,
                    pinned_in: None,
                    login_needed_notice: None,
                })
                .collect(),
        };
        let (seen, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let gate = release.clone();
        let app = Router::new()
            .route("/v1/relays", get(async move || Json(listing)))
            .route(
                "/v1/relays/{address}/machines",
                get(
                    move |axum::extract::Path(address): axum::extract::Path<String>| {
                        let gate = gate.clone();
                        seen.send(address.clone()).unwrap();
                        async move {
                            let answer = match address.as_str() {
                                "slow" => {
                                    gate.notified().await;
                                    RelayMachinesAnswer::Unreachable {
                                        message: "Timed out".into(),
                                    }
                                }
                                "fast" => RelayMachinesAnswer::Listed {
                                    machines: vec![],
                                    cut_short: false,
                                },
                                _ => return Err(http::StatusCode::BAD_GATEWAY),
                            };
                            Ok(Json(RelayMachines { address, answer }))
                        }
                    },
                ),
            );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ticket = ConnectRequest(1);
        let mut found = FoundMachines::default();
        found.begin(ticket);
        found.receive(ticket, discover(local.administration(), None).await);
        let mut jobs = tokio::task::JoinSet::new();
        for (id, address) in found.take_searches() {
            assert_eq!(id, ticket);
            jobs.spawn(discover(local.administration(), Some(address)));
        }
        assert_eq!(jobs.len(), 3);
        for _ in 0..2 {
            let answer = timeout(Duration::from_secs(3), jobs.join_next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            found.receive(ticket, answer);
        }
        assert!(found.groups()[1].status(&found).contains("No other"));
        assert!(found.groups()[3].status(&found).contains("Couldn’t"));
        assert!(found.is_looking());
        found.end();
        release.notify_one();
        found.receive(ticket, jobs.join_next().await.unwrap().unwrap());
        assert!(found.groups().is_empty());
        let mut addresses: Vec<_> = std::iter::from_fn(|| calls.try_recv().ok()).collect();
        addresses.sort();
        assert_eq!(addresses, ["failed", "fast", "slow"]);
        assert!(matches!(
            discover(
                local.attached_administration(Some(uuid::Uuid::new_v4())),
                None
            )
            .await,
            Answer::Offline
        ));
        task.abort();
    }
}
