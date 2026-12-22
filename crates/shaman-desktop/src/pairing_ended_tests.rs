//! Headless desktop tests for leaving for this machine's Landing when a Pairing
//! ends (from either side) or when a Remote is too old or too new to speak with
//! (spec E14, #891).

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::{draft::DraftKey, events::ManagedEvent};
use shaman_client_runtime::RuntimeEvent;
use shaman_protocol::{
    ApprovalId, Origin, RemoteStatus, SessionReference, SessionStandingInputs, TurnStatus,
};

use crate::fixtures;
use crate::testing::{
    Opened, Opening, asked, element, find, hand, land, press, running, server, text_of,
};
use crate::whole_window::prose;
use crate::window::Window;

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn recall_up(rt: &mut Runtime<Window>) {
    rt.update(|w, _| {
        w.composer.anchor = 0;
        w.composer.focus = 0;
        w.composer.focused = true;
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn pairing_removed_from_this_machine_under_open_session_leaves_for_landing_moves_draft_and_shows_strip()
 {
    let Opened { mut rt, .. } = Opening::new().open();
    let mut replies = running(&mut rt);
    let studio = Origin::Remote("studio".to_owned());

    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    // Write a draft on this machine's Landing before moving it to studio.
    rt.update(|w, _| {
        w.composer.text = "Prior local landing draft".to_owned();
        w.composed();
    });
    settle(&mut rt);

    // Turn to studio, open a Session, and write a draft there.
    let session = fixtures::session();
    let snap = fixtures::snapshot(&session, "Studio build");
    let reference = SessionReference::new(studio.clone(), session.id);
    rt.update({
        let studio = studio.clone();
        move |w, _| {
            fixtures::landing_moved(w, studio);
            fixtures::open(w, snap);
            w.show_draft();
            w.composer.text = "Session draft on studio".to_owned();
            w.composed();
        }
    });
    settle(&mut rt);
    let _ = asked(&mut replies);

    // Local Server removes studio: pushes empty Remotes list.
    land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
    settle(&mut rt);

    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert!(
        rt.state.model.open().route().is_none(),
        "open Session closed when Pairing ended"
    );
    assert!(
        find(&rt, "landing").is_some(),
        "main view stands on this machine's Landing"
    );
    assert_eq!(
        text_of(&rt, "notice-strip-text"),
        "studio was removed from this machine."
    );
    assert!(
        rt.state.model.composer_line().is_none(),
        "notice strip alone states the removal; composer line does not duplicate it"
    );
    assert!(find(&rt, "composer-line").is_none());
    assert!(
        rt.state.model.remotes().listed().is_empty(),
        "removed Remote is gone from known Remotes"
    );
    assert_eq!(
        rt.state.composer.text, "Session draft on studio",
        "open Session's draft moved into the Landing's composer"
    );
    assert_eq!(
        rt.state.model.drafts().text(&DraftKey::Landing),
        "Session draft on studio"
    );

    // Pressing Up at the start of the Landing composer recalls the old Landing draft.
    recall_up(&mut rt);
    assert_eq!(
        rt.state.composer.text, "Prior local landing draft",
        "what the Landing previously held moved into Prompt history"
    );
    assert!(
        rt.state
            .model
            .drafts()
            .get(&DraftKey::Session(reference))
            .is_none(),
        "removed Remote's Session draft was cleaned up"
    );
}

#[test]
fn pairing_revoked_by_remote_under_open_session_leaves_for_landing_with_mono_pair_and_history() {
    for via_session_stream in [false, true] {
        let Opened { mut rt, .. } = Opening::new().open();
        let mut replies = running(&mut rt);
        let studio = Origin::Remote("studio".to_owned());

        land(
            &mut rt,
            server(ManagedEvent::Remotes(vec![fixtures::remote(
                "studio",
                "aa",
                RemoteStatus::Available,
            )])),
        );
        rt.update(|w, _| {
            w.composer.text = "Landing text before revoke".to_owned();
            w.composed();
        });
        settle(&mut rt);

        let session = fixtures::session();
        let snap = fixtures::snapshot(&session, "Remote deploy");
        rt.update({
            let studio = studio.clone();
            move |w, _| {
                fixtures::landing_moved(w, studio);
                fixtures::open(w, snap);
                w.show_draft();
                w.composer.text = "Draft kept from revoked session".to_owned();
                w.composed();
            }
        });
        settle(&mut rt);
        let _ = asked(&mut replies);

        let event = ManagedEvent::RemoteFailed {
            status: RemoteStatus::Revoked,
            message: "Remote revoked this pairing".to_owned(),
        };
        if via_session_stream {
            hand(
                &mut rt,
                RuntimeEvent::SessionStreamFailed {
                    origin: studio.clone(),
                    event,
                },
            );
        } else {
            hand(
                &mut rt,
                RuntimeEvent::Catalog {
                    origin: studio.clone(),
                    event,
                },
            );
        }
        settle(&mut rt);

        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert!(rt.state.model.open().route().is_none());
        assert!(find(&rt, "landing").is_some());

        let expected_raw =
            "studio removed this machine. Pair again with a fresh invite using `/pair`.";
        let (expected_rendered, spans) = prose(expected_raw);
        assert_eq!(
            rt.state.notices.current().map(|n| n.text.as_str()),
            Some(expected_raw)
        );
        assert_eq!(text_of(&rt, "notice-strip-text"), expected_rendered);
        let repair = find(&rt, "notice-strip-action").unwrap();
        assert_eq!(repair.role, "button");
        assert_eq!(repair.label.as_deref(), Some("Pair again"));
        assert_eq!(spans.len(), 1);
        assert!(spans[0].mono);
        assert_eq!(
            &expected_rendered[spans[0].start as usize..spans[0].end as usize],
            "/pair"
        );
        assert!(rt.state.model.composer_line().is_none());
        assert!(find(&rt, "composer-line").is_none());

        assert_eq!(rt.state.composer.text, "Draft kept from revoked session");
        recall_up(&mut rt);
        assert_eq!(rt.state.composer.text, "Landing text before revoke");

        // Follow-up Server push marking studio Revoked does not stack or re-trigger.
        land(
            &mut rt,
            server(ManagedEvent::Remotes(vec![fixtures::remote(
                "studio",
                "aa",
                RemoteStatus::Revoked,
            )])),
        );
        settle(&mut rt);
        assert_eq!(
            rt.state.notices.current().map(|n| n.text.as_str()),
            Some(expected_raw)
        );
        assert!(
            !rt.state.catalog_origins().contains(&studio),
            "revoked Remote leaves catalog origins"
        );
        rt.use_clipboard(&rune::clipboard::memory());
        crate::testing::press(&mut rt, "notice-strip-action");
        settle(&mut rt);
        assert!(find(&rt, "invite-retry").is_some());
        rt.paste(crate::invite::example());
        settle(&mut rt);
        assert!(rt.state.model.has_retarget_warning());
    }
}

#[test]
fn revocation_before_the_listing_still_offers_to_pair_again() {
    let Opened { mut rt, .. } = Opening::new().open();
    let _replies = running(&mut rt);
    let origin = Origin::Remote("studio".into());
    rt.update(|w, _| fixtures::landing_moved(w, origin.clone()));
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin,
            event: ManagedEvent::RemoteFailed {
                status: RemoteStatus::Revoked,
                message: "Pairing ended".into(),
            },
        },
    );
    settle(&mut rt);
    let action = find(&rt, "notice-strip-action").unwrap();
    assert_eq!(action.role, "button");
    assert_eq!(action.label.as_deref(), Some("Pair again"));
    rt.use_clipboard(&rune::clipboard::memory());
    press(&mut rt, "notice-strip-action");
    settle(&mut rt);
    assert!(find(&rt, "invite-retry").is_some());
    rt.paste(crate::invite::example());
    settle(&mut rt);
    assert!(find(&rt, "invite-pin").is_some());
    assert!(!rt.state.model.has_retarget_warning());
}

#[test]
fn incompatible_remote_behind_or_ahead_leaves_for_landing_names_side_to_update_and_keeps_pairing() {
    for (status, expected) in [
        (
            RemoteStatus::Behind,
            "studio runs an older Shaman. Update it there to reach it.",
        ),
        (
            RemoteStatus::Ahead,
            "Update Shaman on this machine to reach studio.",
        ),
    ] {
        let Opened { mut rt, .. } = Opening::new().open();
        let mut replies = running(&mut rt);
        let studio = Origin::Remote("studio".to_owned());

        land(
            &mut rt,
            server(ManagedEvent::Remotes(vec![fixtures::remote(
                "studio",
                "aa",
                RemoteStatus::Available,
            )])),
        );
        rt.update(|w, _| {
            w.composer.text = "Old landing prompt".to_owned();
            w.composed();
        });
        settle(&mut rt);

        let session = fixtures::session();
        let snap = fixtures::snapshot(&session, "Incompatible session");
        rt.update({
            let studio = studio.clone();
            move |w, _| {
                fixtures::landing_moved(w, studio);
                fixtures::open(w, snap);
                w.show_draft();
                w.composer.text = "Draft from incompatible remote".to_owned();
                w.composed();
            }
        });
        settle(&mut rt);
        let _ = asked(&mut replies);

        hand(
            &mut rt,
            RuntimeEvent::Catalog {
                origin: studio.clone(),
                event: ManagedEvent::RemoteFailed {
                    status,
                    message: "update Shaman".to_owned(),
                },
            },
        );
        settle(&mut rt);

        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert!(rt.state.model.open().route().is_none());
        assert!(find(&rt, "landing").is_some());
        assert_eq!(text_of(&rt, "notice-strip-text"), expected);
        let lower = expected.to_ascii_lowercase();
        assert!(!lower.contains("version"));
        assert!(!lower.contains("floor"));
        assert!(rt.state.model.composer_line().is_none());

        // Draft moved to Landing, old Landing draft moved into Prompt history.
        assert_eq!(rt.state.composer.text, "Draft from incompatible remote");
        recall_up(&mut rt);
        assert_eq!(rt.state.composer.text, "Old landing prompt");

        // The Pairing still stands on the Server (remains listed under Begin on, where it says which side to update)
        // and does not re-open a background catalog stream in a loop.
        assert_eq!(
            rt.state.model.remotes().named("studio").map(|r| r.status),
            Some(status),
            "Pairing still stands on the Server with its incompatible status"
        );
        assert!(
            !rt.state.catalog_origins().contains(&studio),
            "incompatible Remote does not spin in catalog_origins"
        );

        // `/connect` still lists studio.
        rt.update(|w, tx| w.choose_where_to_begin(tx));
        settle(&mut rt);
        assert!(
            find(&rt, "machine-remote-studio").is_some(),
            "incompatible Remote stays listed under Begin on, to say which side to update"
        );
        press(&mut rt, "machine-remote-studio");
        settle(&mut rt);
        // Asked again as it is chosen, it answers as it did.
        crate::testing::hand_own(
            &mut rt,
            crate::run::OwnAnswer::ChosenRemoteAnswered {
                fingerprint: "aa".to_owned(),
                answered: Some(status),
            },
        );
        settle(&mut rt);
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert_eq!(
            element(&rt, "machine-remote-studio").label.as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn pairing_ended_while_landing_is_elsewhere_drops_rows_withdraws_notifications_and_says_nothing() {
    for (case, event_fn) in [
        (
            "removed from this machine",
            Box::new(|rt: &mut Runtime<Window>| {
                land(
                    rt,
                    server(ManagedEvent::Remotes(vec![fixtures::remote(
                        "laptop",
                        "bb",
                        RemoteStatus::Available,
                    )])),
                );
            }) as Box<dyn Fn(&mut Runtime<Window>)>,
        ),
        (
            "revoked by remote",
            Box::new(|rt: &mut Runtime<Window>| {
                hand(
                    rt,
                    RuntimeEvent::Catalog {
                        origin: Origin::Remote("studio".to_owned()),
                        event: ManagedEvent::RemoteFailed {
                            status: RemoteStatus::Revoked,
                            message: "Remote revoked this pairing".to_owned(),
                        },
                    },
                );
            }),
        ),
        (
            "remote older (Behind)",
            Box::new(|rt: &mut Runtime<Window>| {
                hand(
                    rt,
                    RuntimeEvent::Catalog {
                        origin: Origin::Remote("studio".to_owned()),
                        event: ManagedEvent::RemoteFailed {
                            status: RemoteStatus::Behind,
                            message: "older".to_owned(),
                        },
                    },
                );
            }),
        ),
        (
            "local older (Ahead)",
            Box::new(|rt: &mut Runtime<Window>| {
                hand(
                    rt,
                    RuntimeEvent::Catalog {
                        origin: Origin::Remote("studio".to_owned()),
                        event: ManagedEvent::RemoteFailed {
                            status: RemoteStatus::Ahead,
                            message: "newer".to_owned(),
                        },
                    },
                );
            }),
        ),
    ] {
        let Opened {
            mut rt, recorded, ..
        } = Opening::new().open();
        let mut replies = running(&mut rt);
        let studio = Origin::Remote("studio".to_owned());
        let laptop = Origin::Remote("laptop".to_owned());

        land(
            &mut rt,
            server(ManagedEvent::Remotes(vec![
                fixtures::remote("studio", "aa", RemoteStatus::Available),
                fixtures::remote("laptop", "bb", RemoteStatus::Available),
            ])),
        );
        // Populate rows on Local and studio, plus a standing Notification on studio.
        let now = rt.state.sidebar.clock.now();
        let local_session = fixtures::session();
        let studio_session = fixtures::session();
        let studio_ref = SessionReference::new(studio.clone(), studio_session.id);
        let local_snap = fixtures::snapshot(&local_session, "Local active work");

        rt.update(|w, _| {
            w.model.sidebar_mut().ask_for_sessions();
            let asks = w.listing_asks();
            w.reply(asks);
        });
        settle(&mut rt);
        let mut all_requests = Vec::new();
        for ask in asked(&mut replies) {
            match ask {
                crate::run::Ask::Runtime(
                    shaman_client_runtime::RuntimeRequest::ReconcileCatalogOrigins {
                        requests, ..
                    },
                ) => all_requests.extend(requests),
                crate::run::Ask::Runtime(shaman_client_runtime::RuntimeRequest::ListSessions(
                    req,
                )) => all_requests.push(req),
                _ => {}
            }
        }
        for req in all_requests {
            let items = if *req.origin() == Origin::Local {
                vec![fixtures::listed_at(
                    &local_session,
                    "Local active work",
                    now,
                )]
            } else if *req.origin() == studio {
                vec![fixtures::listed_at(&studio_session, "Studio job", now)]
            } else {
                Vec::new()
            };
            hand(
                &mut rt,
                RuntimeEvent::SessionsListed {
                    request: req,
                    sessions: items,
                },
            );
        }
        rt.update(|w, _| {
            // Keep Landing standing on Local (elsewhere from studio) with a Local Session open.
            fixtures::open(w, local_snap);
        });
        settle(&mut rt);
        // Raise a standing Notification on studio.
        hand(
            &mut rt,
            RuntimeEvent::Catalog {
                origin: studio.clone(),
                event: ManagedEvent::SessionStandingInputsChanged(
                    shaman_protocol::SessionStandingInputsChanged {
                        session_id: studio_session.id,
                        inputs: SessionStandingInputs {
                            pending_approvals: vec![ApprovalId::new()],
                            ..SessionStandingInputs::default()
                        },
                    },
                ),
            },
        );
        settle(&mut rt);
        let studio_row = crate::sessions::key_of(&studio_ref);
        assert!(
            find(&rt, &studio_row).is_some(),
            "{case}: studio row is listed before ending"
        );
        assert_eq!(
            recorded.notifications.standing().len(),
            1,
            "{case}: studio Notification stands before ending"
        );
        let _ = asked(&mut replies);

        // End studio while the Landing stands on Local.
        event_fn(&mut rt);
        settle(&mut rt);

        assert!(
            find(&rt, &studio_row).is_none(),
            "{case}: studio's rows leave the Sidebar"
        );
        assert!(
            recorded.notifications.standing().is_empty(),
            "{case}: studio's standing Notifications are withdrawn"
        );
        assert!(
            find(&rt, "notice-strip-text").is_none(),
            "{case}: nothing is said in the notice strip when the Landing was elsewhere"
        );
        assert!(
            rt.state.model.composer_line().is_none(),
            "{case}: nothing is said on the composer line either"
        );
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert_eq!(
            rt.state.model.open().reference(),
            Some(&SessionReference::new(Origin::Local, local_session.id)),
            "{case}: Local Session stays open untouched"
        );
        assert!(
            rt.state.model.remotes().named("laptop").is_some() && laptop != studio,
            "{case}: other Remotes remain untouched"
        );
    }
}

#[test]
fn pairing_ended_closes_overlays_pickers_diff_sheet_and_restores_composer_focus() {
    let Opened { mut rt, .. } = Opening::new().open();
    let _replies = running(&mut rt);
    let studio = Origin::Remote("studio".to_owned());

    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "aa",
            RemoteStatus::Available,
        )])),
    );
    rt.update(|w, _| {
        w.composer.text = "Keep this landing draft".to_owned();
        w.composed();
    });
    settle(&mut rt);

    // Pass 1: Diff Sheet + Sidebar scope menu open over a studio Session with an empty draft.
    let session = fixtures::session();
    let mut snap = fixtures::snapshot(&session, "Diff session");
    let turn = fixtures::turn(TurnStatus::Completed);
    let edit_id = fixtures::act(&mut snap, fixtures::edit(turn.id, "src/main.rs"));
    snap.turns.push(turn);
    rt.update({
        let studio = studio.clone();
        move |w, _| {
            fixtures::landing_moved(w, studio);
            fixtures::open(w, snap);
            w.open_diff_sheet(edit_id);
            w.sidebar.choosing_scope = true;
        }
    });
    settle(&mut rt);
    assert!(rt.state.model.diff_sheet().is_some());

    // Revoke studio while Diff Sheet and scope menu are open and the Session draft is empty.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: ManagedEvent::RemoteFailed {
                status: RemoteStatus::Revoked,
                message: "Remote revoked this pairing".to_owned(),
            },
        },
    );
    settle(&mut rt);

    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert!(rt.state.model.open().route().is_none());
    assert!(rt.state.model.diff_sheet().is_none());
    assert!(!rt.state.sidebar.choosing_scope);
    assert!(!rt.state.overlay_open());
    assert!(
        rt.state.composer.focused,
        "keyboard focus returns to the Landing's composer"
    );
    assert_eq!(
        rt.state.composer.text, "Keep this landing draft",
        "empty Session draft preserves whatever the Landing composer already held"
    );
    assert_eq!(
        text_of(&rt, "notice-strip-text"),
        "studio removed this machine. Pair again with a fresh invite using /pair."
    );

    // Pass 2: Command Palette open on a Remote that is removed from this machine.
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            "bb",
            RemoteStatus::Available,
        )])),
    );
    rt.update(move |w, _| {
        fixtures::landing_moved(w, studio);
        assert!(w.open_palette());
    });
    settle(&mut rt);
    assert!(rt.state.model.command_palette().is_open());

    land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert!(!rt.state.model.command_palette().is_open());
    assert!(!rt.state.overlay_open());
    assert!(rt.state.composer.focused);
    assert_eq!(
        text_of(&rt, "notice-strip-text"),
        "studio was removed from this machine."
    );
}

#[test]
fn remotes_status_transition_before_remote_failed_and_other_remote_landing_and_unreachable_removal()
{
    // 1. `ManagedEvent::Remotes` transitioning studio to Revoked ahead of `Catalog(RemoteFailed)`
    //    leaves for Landing once, moves draft once, and does not stack a second Notice.
    let Opened { mut rt, .. } = Opening::new().open();
    let _replies = running(&mut rt);
    let studio = Origin::Remote("studio".to_owned());
    let laptop = Origin::Remote("laptop".to_owned());

    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", RemoteStatus::Available),
            fixtures::remote("laptop", "bb", RemoteStatus::Available),
        ])),
    );
    rt.update(|w, _| {
        w.composer.text = "Initial local landing".to_owned();
        w.composed();
    });
    settle(&mut rt);

    let session = fixtures::session();
    let snap = fixtures::snapshot(&session, "Before status transition");
    rt.update({
        let studio = studio.clone();
        move |w, _| {
            fixtures::landing_moved(w, studio);
            fixtures::open(w, snap);
            w.show_draft();
            w.composer.text = "Studio draft before status push".to_owned();
            w.composed();
        }
    });
    settle(&mut rt);

    // Status push arrives first.
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![
            fixtures::remote("studio", "aa", RemoteStatus::Revoked),
            fixtures::remote("laptop", "bb", RemoteStatus::Available),
        ])),
    );
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert_eq!(rt.state.composer.text, "Studio draft before status push");
    assert_eq!(
        text_of(&rt, "notice-strip-text"),
        "studio removed this machine. Pair again with a fresh invite using /pair."
    );

    // Trailing Catalog(RemoteFailed) arrives after we already left: does not overwrite draft or re-raise.
    press(&mut rt, "notice-strip-close");
    settle(&mut rt);
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: studio.clone(),
            event: ManagedEvent::RemoteFailed {
                status: RemoteStatus::Revoked,
                message: "Remote revoked this pairing".to_owned(),
            },
        },
    );
    settle(&mut rt);
    assert!(
        find(&rt, "notice-strip-text").is_none(),
        "trailing RemoteFailed after already leaving does not re-raise a dismissed notice"
    );
    assert_eq!(rt.state.composer.text, "Studio draft before status push");
    recall_up(&mut rt);
    assert_eq!(rt.state.composer.text, "Initial local landing");

    // 2. While the Landing stands on another Remote (`laptop`), removing `studio` says nothing and leaves `laptop`'s
    //    open Session untouched.
    let laptop_session = fixtures::session();
    let laptop_snap = fixtures::snapshot(&laptop_session, "Laptop work");
    let laptop_ref = SessionReference::new(laptop.clone(), laptop_session.id);
    rt.update({
        let laptop = laptop.clone();
        move |w, _| {
            fixtures::landing_moved(w, laptop);
            fixtures::open(w, laptop_snap);
        }
    });
    settle(&mut rt);
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "laptop",
            "bb",
            RemoteStatus::Available,
        )])),
    );
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &laptop);
    assert_eq!(rt.state.model.open().reference(), Some(&laptop_ref));
    assert!(find(&rt, "notice-strip-text").is_none());

    // 3. Removing `laptop` while it is Unreachable clears unreachable indicators and shows the notice strip.
    hand(
        &mut rt,
        RuntimeEvent::Catalog {
            origin: laptop.clone(),
            event: ManagedEvent::Recovering(shaman_client_model::events::RecoveryStatus {
                attempt: 1,
                retry_in: std::time::Duration::from_secs(1),
                unreachable: None,
            }),
        },
    );
    hand(&mut rt, RuntimeEvent::GraceElapsed(laptop));
    settle(&mut rt);
    assert!(find(&rt, "band-unreachable").is_some());
    assert!(find(&rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_some());

    land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
    settle(&mut rt);
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert!(find(&rt, "band-unreachable").is_none());
    assert!(find(&rt, crate::unreachable::UNREACHABLE_LINE_KEY).is_none());
    assert_eq!(
        text_of(&rt, "notice-strip-text"),
        "laptop was removed from this machine."
    );
}
