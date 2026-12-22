//! What this machine remembers was chosen on the Landing (ADR-0129): kept by
//! its own Server across a restart, told to each Client once as it attaches,
//! and following a Remote by its key rather than its name.
use super::*;
use crate::support::PROGRESS_DEADLINE;
use shaman::protocol::{
    AgentSelection, LandingChoice, LandingMachine, LandingMemory, LandingWorkspace, WorkspaceId,
};

/// What a Client attaching now is told is remembered.
async fn remembered_for(config: &ManagedClientConfig) -> LandingMemory {
    let mut client = ManagedClient::connect(config.clone())
        .await
        .expect("attach a Client");
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if let ManagedEvent::LandingMemory(memory) =
                client.next().await.expect("the Client stays attached")
            {
                return *memory;
            }
        }
    })
    .await
    .expect("a Client attaching is told what is remembered")
}

fn chosen_in(machine: &LandingMachine, name: &str) -> LandingWorkspace {
    LandingWorkspace {
        machine: machine.clone(),
        workspace_id: WorkspaceId(name.to_owned()),
        path: name.into(),
    }
}

#[tokio::test]
async fn what_is_chosen_survives_a_restart_and_a_rename_and_an_unpaired_remote_keeps_no_workspace()
{
    let pair = paired_servers("landing-memory").await;
    let config = pair.connecting_client_config.clone();
    let client = &pair.connecting_client;
    assert_eq!(remembered_for(&config).await, LandingMemory::default());

    let remote = LandingMachine::Remote {
        fingerprint: client.list_remotes().await.unwrap()[0].fingerprint.clone(),
    };
    // No Provider of this machine offers it, and it is remembered whole.
    let selection = AgentSelection {
        provider: ProviderId::new("only-there"),
        model: ModelId::new("only-there"),
        options: Vec::new(),
    };
    for choice in [
        LandingChoice::Workspace(chosen_in(&LandingMachine::ThisMachine, "here")),
        LandingChoice::Machine(remote.clone()),
        LandingChoice::Workspace(chosen_in(&remote, "there")),
        LandingChoice::AgentSelection(selection.clone()),
    ] {
        client
            .remember_landing_choice(&choice)
            .await
            .expect("remember the choice");
    }
    let expected = LandingMemory {
        machine: remote.clone(),
        remote_name: Some("workstation".into()),
        workspaces: vec![
            chosen_in(&LandingMachine::ThisMachine, "here"),
            chosen_in(&remote, "there"),
        ],
        agent_selection: Some(selection),
    };
    assert_eq!(remembered_for(&config).await, expected);

    let pair = pair.restart_connecting().await;
    let config = pair.connecting_client_config.clone();
    let client = &pair.connecting_client;
    assert_eq!(remembered_for(&config).await, expected);

    client.rename_remote("workstation", "studio").await.unwrap();
    until_remembered(&config, |memory| {
        memory.remote_name.as_deref() == Some("studio") && memory.workspaces == expected.workspaces
    })
    .await;

    client.remove_remote("studio").await.unwrap();
    until_remembered(&config, |memory| {
        memory.workspaces == [chosen_in(&LandingMachine::ThisMachine, "here")]
            && memory.machine == remote
            && memory.remote_name.as_deref() == Some("studio")
    })
    .await;
    client
        .remember_landing_choice(&LandingChoice::Machine(remote))
        .await
        .expect_err("a machine no longer paired is not remembered anew");

    pair.shutdown().await;
}

/// Waits until a Client attaching is told what `holds` of: the Server follows
/// its Remotes just after it has answered whoever changed them.
async fn until_remembered(config: &ManagedClientConfig, holds: impl Fn(&LandingMemory) -> bool) {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            if holds(&remembered_for(config).await) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the memory follows the Remotes");
}

#[tokio::test]
async fn a_client_already_attached_hears_nothing_of_what_another_chooses() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config root");
    let channel = "landing-memory-onlooker";
    let server = server::spawn(
        ServerConfig::new(state_dir.path(), channel)
            .expect("configure server")
            .with_config_dir(config_dir.path()),
    )
    .await
    .expect("spawn server");
    let config = ManagedClientConfig::new(state_dir.path(), channel).expect("configure a Client");
    let choosing = ManagedClient::connect(config.clone()).await.unwrap();
    let mut onlooker = ManagedClient::connect(config.clone()).await.unwrap();
    receive_initial_state(&mut onlooker).await;

    let here = chosen_in(&LandingMachine::ThisMachine, "here");
    choosing
        .remember_landing_choice(&LandingChoice::Workspace(here.clone()))
        .await
        .unwrap();
    assert_eq!(remembered_for(&config).await.workspaces, [here]);
    // Something the Server does tell every Client, after the choice.
    choosing
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .unwrap();
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match onlooker.next().await.expect("the onlooker stays attached") {
                ManagedEvent::SettingsSnapshot(_) => return,
                ManagedEvent::LandingMemory(memory) => assert_eq!(
                    *memory,
                    LandingMemory::default(),
                    "only what was remembered as it attached is told"
                ),
                _ => {}
            }
        }
    })
    .await
    .expect("the onlooker hears the Setting change");

    drop((choosing, onlooker));
    server.shutdown().await.expect("stop server");
}
