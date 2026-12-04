//! The Broker's caps across Servers: a remote brokered Subagent working,
//! and what it set working there, counts against the concurrency cap of the
//! Server whose Session spawned it, and that Server's caps travel with each
//! spawn for the Remote to hold its tree to as well.

use shaman::protocol::SettingMutation;

use super::*;

#[tokio::test]
async fn a_working_remote_subagent_counts_against_the_spawning_servers_concurrency_cap() {
    let mut paired = PairedServers::start("remote-delegation-cap-here", timings()).await;
    paired
        .peer
        .mutate_setting(SettingMutation::BrokerMaxConcurrentSubagents { value: Some(1) })
        .await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (_session_id, _provider) = working_remote(&mut paired, &mut delegating).await;

    let refused = delegating
        .client
        .refusal(
            "spawn_subagent",
            json!({
                "provider": "claude",
                "model": "haiku",
                "name": "Reader",
                "description": "Read the tests",
                "prompt": "Read the tests.",
            }),
        )
        .await;
    assert!(
        refused.contains("broker.maxConcurrentSubagents"),
        "{refused}"
    );
    let directory = paired.serving.workspace().to_owned();
    let refused = delegating
        .client
        .refusal("spawn_subagent", remote_researcher(&directory))
        .await;
    assert!(
        refused.contains("broker.maxConcurrentSubagents"),
        "{refused}"
    );
    paired.shutdown().await;
}

#[tokio::test]
async fn the_spawning_servers_concurrency_cap_holds_the_tree_a_remote_subagent_heads_there() {
    let mut paired = PairedServers::start("remote-delegation-cap-there", timings()).await;
    paired
        .peer
        .mutate_setting(SettingMutation::BrokerMaxConcurrentSubagents { value: Some(1) })
        .await;
    let mut delegating = delegating(&mut paired.peer).await;
    let directory = paired.serving.workspace().to_owned();
    spawn_remote(&mut delegating, &directory).await;
    let (_remote_provider, mut remote_client) =
        run_spawned_on_broker(&mut paired.serving.provider).await;

    let refused = remote_client
        .refusal(
            "spawn_subagent",
            json!({
                "provider": "claude",
                "model": "haiku",
                "name": "Reader",
                "description": "Read the tests",
                "prompt": "Read the tests.",
            }),
        )
        .await;
    assert!(refused.contains("at most 1"), "{refused}");
    paired.shutdown().await;
}

#[tokio::test]
async fn the_spawning_servers_depth_cap_refuses_a_remote_spawn_before_the_remote_is_asked() {
    let mut paired = PairedServers::start("remote-delegation-depth-here", timings()).await;
    paired
        .peer
        .mutate_setting(SettingMutation::BrokerMaxDepth { value: Some(1) })
        .await;
    let mut delegating = delegating(&mut paired.peer).await;
    let directory = paired.serving.workspace().to_owned();

    let refused = delegating
        .client
        .refusal("spawn_subagent", remote_researcher(&directory))
        .await;
    assert!(refused.contains("broker.maxDepth"), "{refused}");
    assert!(refused.contains("nothing was spawned"), "{refused}");
    assert!(
        timeout(
            std::time::Duration::from_millis(200),
            paired.serving.provider.next_start()
        )
        .await
        .is_err(),
        "nothing is spawned on the Remote"
    );
    paired.shutdown().await;
}
