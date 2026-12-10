//! Aliased GraphQL batching: nodes read together go out as one query, each
//! under an alias of its own, as many as a batch takes; a node the host
//! cannot answer fails alone; and a batch never mixes tokens.

use std::time::Duration;

use futures_util::future::join_all;
use serde_json::{Value, json};
use shaman::{
    forge::{BatchNode, BatchPolicy, ForgeHost, Priority},
    protocol::ForgeErrorKind,
};

use super::fixture::{Fixture, access_to};
use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor};

/// The node reading the repository `o/<name>`, its names as variables.
fn repository(name: &str) -> BatchNode {
    BatchNode::new("repository(owner: $owner, name: $name) { name }")
        .variable("owner", "String!", "o")
        .variable("name", "String!", name)
}

#[tokio::test]
async fn nodes_read_together_go_out_as_one_aliased_query_each() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    // Each node answered with the name it was asked for: the value of the
    // variable its `name` argument names.
    fake.on_graphql_field("repository", |field, variables| {
        let variable = field
            .arguments
            .split("name: $")
            .nth(1)
            .and_then(|rest| {
                rest.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .next()
            })
            .unwrap_or_default()
            .to_owned();
        json!({ "variable": variable, "name": variables[&variable] })
    });
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_token")]));
    let policy = BatchPolicy {
        nodes: 25,
        window: Duration::from_millis(100),
    };
    let names = (0..30).map(|at| format!("r{at}")).collect::<Vec<_>>();
    let answers = join_all(names.iter().map(|name| {
        let forge = fixture.forge.clone();
        let selection = repository(name);
        async move {
            forge
                .batched(
                    &ForgeHost::github(),
                    Priority::Background,
                    policy,
                    selection,
                    None,
                )
                .await
        }
    }))
    .await;
    for (name, answer) in names.iter().zip(answers) {
        let answer: Value = answer.expect("every node is answered");
        assert_eq!(answer["name"], name.as_str(), "{answer}");
    }
    let mut sizes = fake.graphql_batch_sizes();
    sizes.sort_unstable();
    assert_eq!(sizes, [5, 25]);
    for request in fake.graphql_requests() {
        assert!(request.fields.iter().all(|field| field.alias.is_some()));
        // No name was spliced into the query: each rides as a variable.
        assert!(!request.query.contains("\"r1"), "{}", request.query);
        assert_eq!(
            request.variables.as_object().unwrap().len(),
            request.fields.len() * 2
        );
    }
}

#[tokio::test]
async fn a_node_the_host_cannot_answer_fails_alone() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql(FakeResponse::json(json!({
        "data": { "n0": { "name": "here" }, "n1": null },
        "errors": [{
            "type": "NOT_FOUND",
            "path": ["n1"],
            "message": "Could not resolve to a Repository with the name 'o/gone'.",
        }],
    })));
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_token")]));
    let policy = BatchPolicy {
        nodes: 2,
        window: Duration::from_secs(5),
    };
    let here = repository("here");
    let gone = repository("gone");
    let forge = &fixture.forge;
    let github = ForgeHost::github();
    let (found, missing) = tokio::join!(
        forge.batched(&github, Priority::Interactive, policy, here, None),
        forge.batched(&github, Priority::Interactive, policy, gone, None),
    );
    assert_eq!(found.unwrap(), json!({ "name": "here" }));
    assert_eq!(missing.unwrap_err().kind, ForgeErrorKind::NotFound);
    // Two nodes filled the batch, which went out without waiting its window.
    assert_eq!(fake.graphql_batch_sizes(), [2]);
}

#[tokio::test]
async fn a_batch_holds_one_token_s_nodes_alone() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on_graphql_field("repository", |_, _| json!({ "name": "r" }));
    fake.on(
        reqwest::Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    );
    let fixture = Fixture::new(access_to(&fake, &[("GH_TOKEN", "ghp_env")]));
    let env = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    fixture
        .forge
        .save_token(
            &ForgeHost::github(),
            zeroize::Zeroizing::new("ghp_saved".to_owned()),
        )
        .await
        .unwrap();
    let saved = fixture
        .forge
        .credential(&ForgeHost::github(), None)
        .await
        .unwrap();
    assert_ne!(env.fingerprint(), saved.fingerprint());
    let policy = BatchPolicy {
        nodes: 10,
        window: Duration::from_millis(100),
    };
    let selection = repository("r");
    let forge = &fixture.forge;
    let github = ForgeHost::github();
    let (a, b, c) = tokio::join!(
        forge.batched(
            &github,
            Priority::Broker,
            policy,
            selection.clone(),
            Some(&env)
        ),
        forge.batched(
            &github,
            Priority::Broker,
            policy,
            selection.clone(),
            Some(&saved)
        ),
        forge.batched(&github, Priority::Broker, policy, selection, Some(&env)),
    );
    a.unwrap();
    b.unwrap();
    c.unwrap();
    let mut by_token = fake
        .requests()
        .into_iter()
        .filter(|request| request.graphql.is_some())
        .map(|request| {
            (
                request.authorization().unwrap().to_owned(),
                request.graphql.unwrap().fields.len(),
            )
        })
        .collect::<Vec<_>>();
    by_token.sort();
    assert_eq!(
        by_token,
        [
            ("Bearer ghp_env".to_owned(), 2),
            ("Bearer ghp_saved".to_owned(), 1)
        ]
    );
}
