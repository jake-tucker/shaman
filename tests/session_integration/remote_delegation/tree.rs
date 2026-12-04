//! The one tree a top-level Session heads, across Servers: a remote brokered
//! Subagent stands in it where it spawned, naming its Remote, and the
//! Sessions it spawned there stand beneath it, each carried whole whenever
//! anything of it moves.

use shaman::protocol::SubagentTreeChange;

use super::*;
use crate::session_integration::subagent_tree::{changes_until, open_tree};

#[tokio::test]
async fn the_parents_tree_holds_a_remote_subagent_and_what_it_spawned_there_naming_where_each_lives()
 {
    let mut paired = PairedServers::start("remote-delegation-tree", timings()).await;
    let remote = the_remote(&paired).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let directory = paired.serving.workspace().to_owned();
    let answer = spawn_remote(&mut delegating, &directory).await;
    let session_id: SessionId =
        serde_json::from_value(answer["session_id"].clone()).expect("a session_id");
    let (_remote_provider, mut remote_client) =
        run_spawned_on_broker(&mut paired.serving.provider).await;
    let grandchild = remote_client
        .spawn_subagent(json!({
            "provider": "claude",
            "model": "haiku",
            "name": "Reader",
            "description": "Read the tests",
            "prompt": "Read the tests.",
        }))
        .await;
    let (grandchild_provider, _) = run_spawned(&mut paired.serving.provider).await;

    let descriptor = paired.peer.descriptor();
    let tree = timeout(PROGRESS_DEADLINE, async {
        loop {
            let (tree, _) = open_tree(&descriptor, delegating.caller).await;
            if tree.subagents.len() == 2 {
                return tree;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the tree comes to hold the remote Subagent and what it spawned there");
    let [entry, beneath] = tree.subagents.as_slice() else {
        unreachable!()
    };
    assert_eq!(entry.session_id, session_id);
    assert_eq!(entry.origin.as_deref(), Some(REMOTE));
    assert_eq!(
        entry.origin_fingerprint.as_deref(),
        Some(remote.fingerprint.as_str())
    );
    assert_eq!(entry.parent_session_id, delegating.caller);
    assert_eq!(entry.parent_origin, None);
    assert!(entry.brokered);
    assert_eq!(entry.status, ActivityStatus::Active);
    assert!(!entry.unanswered);
    assert_eq!(beneath.session_id, grandchild);
    assert_eq!(beneath.origin.as_deref(), Some(REMOTE));
    assert_eq!(beneath.parent_session_id, session_id);
    assert_eq!(beneath.parent_origin.as_deref(), Some(REMOTE));
    assert_eq!(beneath.name, "Reader");

    let (tree, mut updates) = open_tree(&descriptor, delegating.caller).await;
    let mut revision = tree.revision;
    complete(&grandchild_provider).await;
    let changes = timeout(
        PROGRESS_DEADLINE,
        changes_until(&mut updates, &mut revision, |change| {
            matches!(
                change,
                SubagentTreeChange::SubagentSpawned { entry }
                    if entry.session_id == grandchild
                        && entry.status == ActivityStatus::Completed
            )
        }),
    )
    .await
    .expect("what the Remote holds beneath it is carried whole as it moves");
    assert!(
        changes.iter().all(|change| !matches!(
            change,
            SubagentTreeChange::SubagentWorkingChanged { session_id, .. }
                if *session_id == grandchild
        )),
        "a Session on a Remote is never named by its identity alone: {changes:?}"
    );
    paired.shutdown().await;
}
