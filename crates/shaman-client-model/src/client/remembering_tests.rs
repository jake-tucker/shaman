//! What a Client hands its own Server to remember of what was chosen on the
//! Landing, and says where it could not be.

use shaman_protocol::{LandingChoice, LandingMachine, LandingWorkspace, Origin, ResolvedWorkspace};

use super::ClientModel;
use crate::{
    entrance::{ClientEvent, ClientTransition, ReaderAct},
    events::ManagedEvent,
    fixtures::{act, apply, model, own_lifecycle, paired, root, studio},
};

fn remembers(model: &mut ClientModel, chosen: ReaderAct) -> LandingChoice {
    match act(model, chosen).transition {
        ClientTransition::RememberLandingChoice(choice) => choice,
        other => panic!("its own Server is told, not {other:?}"),
    }
}

#[test]
fn a_machine_and_a_workspace_are_remembered_by_what_a_rename_leaves_alone() {
    let mut model = model();
    own_lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![paired("studio", "aa")]),
    );
    act(&mut model, ReaderAct::MoveLanding(studio()));
    let machine = LandingMachine::Remote {
        fingerprint: "aa".to_owned(),
    };
    assert_eq!(
        remembers(&mut model, ReaderAct::RememberLandingMachine),
        LandingChoice::Machine(machine.clone())
    );

    let stands = ResolvedWorkspace::directory(root().join("widget"));
    model.adopt_landing(stands.clone());
    assert_eq!(
        remembers(
            &mut model,
            ReaderAct::LandedIn(crate::landing::LandedBy::Choice)
        ),
        LandingChoice::Workspace(LandingWorkspace {
            machine,
            workspace_id: stands.workspace.id,
            path: stands.workspace.path,
        })
    );

    act(&mut model, ReaderAct::MoveLanding(Origin::Local));
    assert_eq!(
        remembers(&mut model, ReaderAct::RememberLandingMachine),
        LandingChoice::Machine(LandingMachine::ThisMachine)
    );
}

#[test]
fn a_choice_that_was_not_saved_is_said_and_stands() {
    let mut model = model();
    own_lifecycle(
        &mut model,
        ManagedEvent::Remotes(vec![paired("studio", "aa")]),
    );
    act(&mut model, ReaderAct::MoveLanding(studio()));
    remembers(&mut model, ReaderAct::RememberLandingMachine);
    apply(
        &mut model,
        ClientEvent::LandingChoiceNotRemembered("the disk is full".to_owned()),
    );
    assert_eq!(
        model.composer_line(),
        Some("Your choice won't be remembered: the disk is full")
    );
    assert_eq!(*model.landing_origin(), studio());
}
