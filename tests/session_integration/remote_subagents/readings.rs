//! `GET /v1/sessions/{session_id}/brokered-reading`: how a remote brokered
//! Subagent stands, as the Peer owning it reads it — its latest stretch of
//! work, what it last wrote, and what its entry in the Peer's tree says.

use shaman::protocol::{BrokeredSubagentReading, BrokeredSubagentStatus};

use super::*;

#[tokio::test]
async fn the_owning_peer_reads_how_its_subagent_stands_as_it_works_and_once_it_settles() {
    let mut paired = PairedServers::start("remote-reading", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;

    let working: BrokeredSubagentReading = brokered_reading(&paired.peer, session_id)
        .await
        .json()
        .await
        .expect("decode the reading");
    assert_eq!(working.status, BrokeredSubagentStatus::Working);
    assert!(working.owes_more);
    assert_eq!(working.title, "Map the seams");
    assert!(working.working_since.is_some());
    assert_eq!(
        dunce_path(&working.workspace_path),
        dunce_path(paired.serving.workspace()),
        "it names the Workspace it works in here"
    );

    write_agent_message(&provider, "The seams are the storage traits.").await;
    complete(&provider).await;
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.session.working_since.is_none(),
    )
    .await;
    let settled: BrokeredSubagentReading = brokered_reading(&paired.peer, session_id)
        .await
        .json()
        .await
        .expect("decode the reading");
    assert_eq!(settled.status, BrokeredSubagentStatus::Completed);
    assert_eq!(
        settled.message.as_deref(),
        Some("The seams are the storage traits.")
    );
    assert!(!settled.owes_more);
    assert!(settled.duration_ms.is_some());

    paired.shutdown().await;
}

/// `path` read canonically, as both a temporary directory and the Workspace
/// a Server presents for it are on a platform that links one to the other.
fn dunce_path(path: &std::path::Path) -> std::path::PathBuf {
    shaman::paths::canonical(path).unwrap_or_else(|_| path.to_owned())
}
