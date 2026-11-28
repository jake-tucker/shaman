use std::{collections::BTreeSet, time::Duration};

use shaman_protocol::Outlook;

use super::{sync_reconnect_grace, wait_for_reconnect_grace};

/// The graces armed follow what the Client holds back: one apiece for a
/// loss newly arrived, and none at all for an Origin that has answered
/// again. Driven end to end at millisecond scale so no test waits a
/// production grace out.
#[tokio::test]
async fn a_grace_is_armed_per_loss_and_given_up_when_the_origin_answers() {
    let grace = Duration::from_millis(5);
    let studio = Outlook::Remote("studio".to_owned());
    let laptop = Outlook::Remote("laptop".to_owned());
    let mut armed = Vec::new();

    sync_reconnect_grace(&mut armed, &BTreeSet::from([studio.clone()]), grace);
    assert_eq!(armed.len(), 1);

    // A second loss takes a grace of its own; the first keeps the one it
    // was already serving rather than starting over.
    sync_reconnect_grace(
        &mut armed,
        &BTreeSet::from([studio.clone(), laptop.clone()]),
        grace,
    );
    assert_eq!(
        armed.iter().map(|(outlook, _)| outlook).collect::<Vec<_>>(),
        vec![&studio, &laptop]
    );

    // The first Origin answers again, so its grace is given up and the
    // one still recovering is what comes due.
    sync_reconnect_grace(&mut armed, &BTreeSet::from([laptop.clone()]), grace);
    assert_eq!(armed.len(), 1);
    assert_eq!(wait_for_reconnect_grace(&mut armed).await, laptop);

    // Everything answers: nothing is armed, so the graces wake an idle
    // Client no more.
    sync_reconnect_grace(&mut armed, &BTreeSet::new(), grace);
    assert!(armed.is_empty());
}

/// Each Origin's loss is held back for a grace of its own, and they come
/// due in the order they were armed — so waiting on the front of the queue
/// waits on all of them.
#[tokio::test]
async fn each_origins_grace_comes_due_in_the_order_it_was_armed() {
    let studio = Outlook::Remote("studio".to_owned());
    let laptop = Outlook::Remote("laptop".to_owned());
    let mut armed = vec![
        (
            studio.clone(),
            Box::pin(tokio::time::sleep(Duration::from_millis(5))),
        ),
        (
            laptop.clone(),
            Box::pin(tokio::time::sleep(Duration::from_millis(25))),
        ),
    ];

    assert_eq!(wait_for_reconnect_grace(&mut armed).await, studio);
    drop(armed.remove(0));
    assert_eq!(wait_for_reconnect_grace(&mut armed).await, laptop);
    drop(armed.remove(0));

    // Nothing armed is nothing to wake for: the graces wake an idle
    // Client no more.
    assert!(
        tokio::time::timeout(
            Duration::from_millis(15),
            wait_for_reconnect_grace(&mut armed),
        )
        .await
        .is_err()
    );
}
