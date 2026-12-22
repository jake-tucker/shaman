//! Headless tests for a tree whose Subagents work in other Workspaces and on other Servers (#971, spec #958 E2–E6): how
//! the Aside, a delegation's Transcript row, the band, the Subagent bar, the Subagent Picker and an OS Notification
//! present and open them, the Landing staying on the tree's heading Origin throughout. The tree is
//! `fixtures::remote_tree`'s.

use rune::Runtime;
use shaman_client_model::events::{ManagedEvent, SubagentTreeEvent};
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{Origin, RemoteStatus, SessionReference, SessionSnapshot, SessionTimestamp};

use crate::fixtures;
use crate::fixtures::remote_tree::{
    STUDIO_FP, Tree, p_snapshot, r_snapshot, r_worktree, studio, tree,
};
use crate::testing::{Opened, Opening, asked, hand, land, press, running, server};
use crate::window::Window;

fn settle(rt: &mut Runtime<Window>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

fn hand_attached(rt: &mut Runtime<Window>, reference: SessionReference, snapshot: SessionSnapshot) {
    hand(
        rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot),
        },
    );
    settle(rt);
}

fn hand_tree(rt: &mut Runtime<Window>, through: SessionReference, tree: &Tree) {
    hand(
        rt,
        RuntimeEvent::SubagentTree {
            through,
            event: SubagentTreeEvent::Snapshot(tree.snapshot.clone()),
        },
    );
    settle(rt);
}

/// A window paired with `studio`, with `P` open and its tree in hand.
fn opened_on_p(tree: &Tree) -> (Runtime<Window>, Replies<crate::run::Desktop>) {
    let Opened { mut rt, .. } = Opening::new().open();
    let mut replies = running(&mut rt);
    land(
        &mut rt,
        server(ManagedEvent::Remotes(vec![fixtures::remote(
            "studio",
            STUDIO_FP,
            RemoteStatus::Available,
        )])),
    );
    let p_ref = tree.p_ref();
    rt.update({
        let p_ref = p_ref.clone();
        move |window, _| window.open_session(p_ref)
    });
    hand_attached(&mut rt, p_ref.clone(), p_snapshot(tree));
    hand_tree(&mut rt, p_ref, tree);
    let _ = asked(&mut replies);
    (rt, replies)
}

/// Opens the fold a working Turn's delegations stand behind.
fn open_turn_folds(rt: &mut Runtime<Window>) {
    rt.update(|window, _| {
        let turns = window
            .model
            .open()
            .snapshot()
            .expect("a Session is open")
            .turns
            .iter()
            .map(|turn| turn.id)
            .collect::<Vec<_>>();
        for turn in turns {
            window.toggle_turn(turn);
        }
    });
    settle(rt);
}

fn attaches(replies: &mut Replies<crate::run::Desktop>) -> Vec<SessionReference> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(
                RuntimeRequest::Attach(session) | RuntimeRequest::ViewAndAttach(session),
            ) => Some(session),
            _ => None,
        })
        .collect()
}

#[test]
fn opening_a_remote_subagent_from_the_aside_keeps_the_landing_on_the_trees_origin() {
    let tree = tree();
    let (mut rt, mut replies) = opened_on_p(&tree);

    press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
    settle(&mut rt);

    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert_eq!(rt.state.model.open().route(), Some(&tree.r_ref()));
    assert_eq!(attaches(&mut replies), vec![tree.r_ref()]);

    hand_attached(
        &mut rt,
        tree.r_ref(),
        r_snapshot(&tree, SessionTimestamp(crate::testing::NOW)),
    );
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert_eq!(rt.state.model.open().reference(), Some(&tree.r_ref()));
    assert_eq!(
        rt.state.model.sidebar_highlight(),
        Some(tree.p_ref()),
        "the Sidebar stays on P"
    );

    // Back walks to P, on this machine, where the Landing stands on.
    press(&mut rt, crate::subagent::SUBAGENT_BAR_BACK_KEY);
    assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));
}

mod aside {
    use shaman_protocol::{Origin, SessionReference};

    use super::*;
    use crate::aside::{STOP_SUBAGENT, detail_key, entry_key, place_key};
    use crate::testing::{element, find, text_of, within};

    fn texts_within(rt: &Runtime<Window>, key: &str) -> Vec<String> {
        within(rt, key)
            .into_iter()
            .filter_map(|element| element.text)
            .collect()
    }

    #[test]
    fn subagents_name_models_from_each_sessions_own_catalog() {
        let mut tree = tree();
        tree.snapshot.top_level.model = Some(shaman_protocol::ModelId::new("claude-sonnet-4-6"));
        let (mut rt, _replies) = opened_on_p(&tree);
        for (origin, name) in [(Origin::Local, "Local Sonnet"), (studio(), "Studio Sonnet")] {
            let mut catalog = fixtures::sample_model_catalog();
            catalog.providers[0].models[0].display_name = name.to_owned();
            hand(
                &mut rt,
                RuntimeEvent::Catalog {
                    origin,
                    event: ManagedEvent::ModelCatalog(catalog),
                },
            );
        }
        settle(&mut rt);

        for (session, expected) in [
            (tree.p_ref(), "Claude · Local Sonnet"),
            (tree.l_ref(), "Builder · Local Sonnet"),
            (tree.r_ref(), "Scout · Studio Sonnet"),
        ] {
            let detail = texts_within(&rt, &detail_key(&session));
            assert!(
                detail.iter().any(|text| text == expected),
                "{expected} missing in {detail:?}"
            );
        }

        rt.update(|window, _| assert!(window.open_subagent_picker()));
        settle(&mut rt);
        let scout = crate::subagent::picker_row_key(&tree.r_ref());
        assert!(text_of(&rt, &scout).contains("Scout · Studio Sonnet"));
        press(&mut rt, &scout);
        hand_attached(
            &mut rt,
            tree.r_ref(),
            r_snapshot(&tree, SessionTimestamp(crate::testing::NOW)),
        );
        assert_eq!(
            text_of(&rt, crate::subagent::SUBAGENT_BAR_MODEL_KEY),
            "Studio Sonnet"
        );
    }

    #[test]
    fn an_entry_working_elsewhere_than_its_spawner_names_where_on_a_line_of_its_own() {
        let tree = tree();
        let (rt, _replies) = opened_on_p(&tree);

        // R lives on studio, in another Workspace than P: its Remote and Workspace, each beside its Icon.
        let r = tree.r_ref();
        assert_eq!(text_of(&rt, &format!("{}-remote", place_key(&r))), "studio");
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", place_key(&r))),
            "ledger"
        );
        let r_place = texts_within(&rt, &place_key(&r));
        assert!(
            r_place.contains(&shaman_icons::MONITOR.to_string())
                && r_place.contains(
                    &shaman_icons::glyph("md-book_open_variant")
                        .unwrap()
                        .to_string()
                ),
            "the Remote's and the Workspace's Icons stand beside their names: {r_place:?}"
        );
        // Its place stands between its Title and its detail line.
        let title = element(&rt, &format!("{}-title", entry_key(&r))).rect;
        let place = element(&rt, &place_key(&r)).rect;
        let detail = element(&rt, &detail_key(&r)).rect;
        assert!(title[1] < place[1] && place[1] < detail[1]);
        // Its detail line names its Agent and Model alone, no Provider.
        assert_eq!(
            text_of(&rt, &detail_key(&r)).lines().next(),
            Some("Scout · claude-sonnet-4-6")
        );

        // C works where R, its spawner, does: two lines.
        assert!(find(&rt, &place_key(&tree.c_ref())).is_none());

        // L works on this machine in another Workspace: its Workspace alone.
        let l = tree.l_ref();
        assert!(find(&rt, &format!("{}-remote", place_key(&l))).is_none());
        assert_eq!(text_of(&rt, &format!("{}-workspace", place_key(&l))), "api");
    }

    #[test]
    fn the_top_level_entry_names_its_own_workspace_only_where_the_tree_spans_places() {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        let p = tree.p_ref();
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", place_key(&p))),
            "work"
        );

        // A tree all in one place names none.
        let mut alike = super::tree();
        alike.snapshot.top_level.session_id = tree.p.id;
        alike
            .snapshot
            .subagents
            .retain(|entry| entry.origin.is_none());
        for entry in &mut alike.snapshot.subagents {
            entry.workspace_path = fixtures::workspace();
        }
        hand_tree(&mut rt, p.clone(), &alike);
        assert!(find(&rt, &place_key(&p)).is_none());
    }

    #[test]
    fn an_entry_on_an_unpaired_server_says_so_and_neither_opens_nor_stops() {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        // A Server this Client holds no Pairing with is named as the tree's Server names it.
        let u = SessionReference::new(Origin::Local, tree.u);
        assert_eq!(
            text_of(&rt, &detail_key(&u)).lines().next(),
            Some("Archivist · not paired with attic")
        );
        let row = element(&rt, &entry_key(&u));
        assert_ne!(row.role, "button", "it opens nothing");
        let (ux, uy) = rt.find(&entry_key(&u)).unwrap();
        rt.secondary_down(ux, uy);
        rt.secondary_up(ux, uy);
        rt.frame(0.0);
        assert!(rt.popup_menu().is_none(), "nor stops");
        assert_eq!(text_of(&rt, &format!("{}-remote", place_key(&u))), "attic");
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", place_key(&u))),
            "boxes",
            "a Server this Client cannot reach spells no path of its: the last part names it, on either separator"
        );

        press(&mut rt, &entry_key(&u));
        assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));
    }

    #[test]
    fn an_entry_whose_remote_does_not_answer_is_dimmed_keeps_its_place_and_neither_opens_nor_stops()
    {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        let n = SessionReference::new(studio(), tree.n);
        assert_eq!(text_of(&rt, &detail_key(&n)), "Mute · not answering");
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", place_key(&n))),
            "ledger",
            "its last-known place stays"
        );
        let row = element(&rt, &entry_key(&n));
        assert_ne!(row.role, "button");
        assert!(row.opacity < 1.0, "dimmed");
        let (nx, ny) = rt.find(&entry_key(&n)).unwrap();
        rt.secondary_down(nx, ny);
        rt.secondary_up(nx, ny);
        rt.frame(0.0);
        assert!(rt.popup_menu().is_none());
        // R, working and reachable on studio, stops via its secondary-press menu.
        let (rx, ry) = rt.find(&entry_key(&tree.r_ref())).unwrap();
        rt.secondary_down(rx, ry);
        rt.secondary_up(rx, ry);
        rt.frame(0.0);
        let r_stop = rt.popup_menu().and_then(|menu| {
            menu.entries().iter().find_map(|entry| match entry {
                rune::PopupEntry::Item(item) if item.id() == STOP_SUBAGENT.0 => {
                    Some(item.is_enabled())
                }
                _ => None,
            })
        });
        assert_eq!(r_stop, Some(true));
        rt.resolve_popup(None).unwrap();
        rt.frame(0.0);

        press(&mut rt, &entry_key(&n));
        assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));
    }
}

mod transcript {
    use super::*;
    use crate::testing::{element, said_by, text_of};
    use crate::transcript::{line_key, text_key};

    #[test]
    fn a_delegation_names_where_its_subagent_was_spawned_where_that_differs() {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        super::open_turn_folds(&mut rt);
        let said = |subagent| text_of(&rt, &text_key(&tree.delegation_key(subagent)));

        assert_eq!(said(tree.r), "Scout · studio › ledger: Survey the ledger");
        assert_eq!(said(tree.l), "Builder · api: Build the api");
        assert_eq!(said(tree.u), "Archivist · attic: Dust the attic");
        assert_eq!(
            said(tree.s),
            "Helper: Tidy up",
            "spawned where P works, it names nowhere"
        );
        assert!(
            said_by(&rt, &line_key(&tree.delegation_key(tree.r)))
                .is_some_and(|line| line.contains("studio › ledger")),
            "the place is said in the row's own words too"
        );
    }

    #[test]
    fn an_open_remote_subagents_model_is_named_by_its_own_servers_catalog() {
        use shaman_protocol::{
            AgentId, AgentIdentity, AgentSelection, ModelAvailability, ModelCatalog,
            ModelDescriptor, ModelId, ProviderCatalogStatus, ProviderId, ProviderModelCatalog,
        };

        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        // A Provider only studio hosts, which this machine's catalog never names.
        hand(
            &mut rt,
            RuntimeEvent::Catalog {
                origin: studio(),
                event: ManagedEvent::ModelCatalog(ModelCatalog {
                    providers: vec![ProviderModelCatalog {
                        provider: ProviderId::new("kiro"),
                        display_name: "Kiro".to_owned(),
                        models: vec![ModelDescriptor {
                            provider: ProviderId::new("kiro"),
                            id: ModelId::new("kiro-sonnet"),
                            display_name: "Kiro Sonnet".to_owned(),
                            description: String::new(),
                            is_default: true,
                            availability: ModelAvailability::Available,
                            options: Vec::new(),
                            details: Default::default(),
                        }],
                        status: ProviderCatalogStatus::Fresh,
                        approval_posture: None,
                        kind: None,
                        capabilities: None,
                    }],
                }),
            },
        );
        press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
        let mut working = r_snapshot(&tree, SessionTimestamp(crate::testing::NOW));
        working.turns.last_mut().expect("R works in a Turn").agent = Some(AgentIdentity {
            agent: AgentId::new("kiro-agent"),
            selection: AgentSelection {
                provider: ProviderId::new("kiro"),
                model: ModelId::new("kiro-sonnet"),
                options: Vec::new(),
            },
        });
        hand_attached(&mut rt, tree.r_ref(), working);
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);

        let detail = text_of(
            &rt,
            &format!("{}-detail", crate::transcript::WORKING_INDICATOR),
        );
        assert!(
            detail.starts_with("Kiro Sonnet · "),
            "R's Model is named as studio's catalog names it, though the Landing stands on this machine: {detail:?}"
        );
    }

    #[test]
    fn a_delegation_names_its_place_after_its_name_whatever_else_it_says() {
        let tree = tree();
        let (mut rt, _replies) = opened_on_p(&tree);
        let mut snapshot = p_snapshot(&tree);
        for activity in &mut snapshot.activities {
            if let shaman_protocol::Activity::Subagent {
                session_id,
                description,
                status,
                duration_ms,
                ..
            } = activity
            {
                if *session_id == tree.r {
                    // Asked nothing it put in words.
                    description.clear();
                }
                if *session_id == tree.l {
                    *status = shaman_protocol::ActivityStatus::Completed;
                    *duration_ms = Some(24_000);
                }
            }
        }
        hand_attached(&mut rt, tree.p_ref(), snapshot);
        super::open_turn_folds(&mut rt);
        let said = |subagent| text_of(&rt, &text_key(&tree.delegation_key(subagent)));
        assert_eq!(said(tree.r), "Scout · studio › ledger");
        assert_eq!(said(tree.l), "Builder · api: Build the api · 24s");
    }

    #[test]
    fn a_delegation_opens_its_subagent_where_this_client_reaches_it_and_not_where_it_does_not() {
        let tree = tree();
        let (mut rt, mut replies) = opened_on_p(&tree);
        super::open_turn_folds(&mut rt);

        let role = |rt: &Runtime<Window>, subagent| {
            element(rt, &line_key(&tree.delegation_key(subagent))).role
        };
        assert_eq!(role(&rt, tree.r), "button");
        assert_ne!(
            role(&rt, tree.u),
            "button",
            "a row on an unpaired server opens nothing"
        );
        press(&mut rt, &tree.delegation_key(tree.u));
        assert_eq!(rt.state.model.open().route(), Some(&tree.p_ref()));

        // The Pairing with studio ends: R's row, drawn already, is drawn again as one that opens nothing.
        land(&mut rt, server(ManagedEvent::Remotes(Vec::new())));
        settle(&mut rt);
        assert_ne!(role(&rt, tree.r), "button");
        land(
            &mut rt,
            server(ManagedEvent::Remotes(vec![fixtures::remote(
                "studio",
                "studio-fp",
                RemoteStatus::Available,
            )])),
        );
        settle(&mut rt);
        assert_eq!(role(&rt, tree.r), "button");

        press(&mut rt, &tree.delegation_key(tree.r));
        assert_eq!(rt.state.model.open().route(), Some(&tree.r_ref()));
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert_eq!(attaches(&mut replies), vec![tree.r_ref()]);
    }
}

mod band_and_bar {
    use rune::{Key, KeyEvent, Mods};

    use crate::fixtures::remote_tree::r_posture;

    use super::*;
    use crate::subagent::{
        SUBAGENT_BAR_BACK_KEY, SUBAGENT_BAR_KEY, SUBAGENT_BAR_NAME_KEY, SUBAGENT_BAR_POSTURE_KEY,
        SUBAGENT_BAR_STANDING_KEY, SUBAGENT_BAR_STOP_KEY, SUBAGENT_BAR_SUBAGENTS_KEY,
    };
    use crate::testing::{element, find, text_of};
    use crate::unreachable::UNREACHABLE_LINE_TEXT_KEY;

    fn left(rt: &Runtime<Window>, key: &str) -> f32 {
        element(rt, key).rect[0]
    }

    fn in_order(rt: &Runtime<Window>, keys: &[&str]) {
        for pair in keys.windows(2) {
            assert!(
                left(rt, pair[0]) < left(rt, pair[1]),
                "{} before {}",
                pair[0],
                pair[1]
            );
        }
    }

    /// `R` opened from P's tree, its branch read by studio.
    fn r_open(tree: &Tree) -> (Runtime<Window>, Replies<crate::run::Desktop>) {
        let (mut rt, mut replies) = opened_on_p(tree);
        press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
        rt.update(|window, _| {
            fixtures::reads_branch(window, &studio(), &r_worktree(), "ledger-audit");
        });
        hand_attached(
            &mut rt,
            tree.r_ref(),
            r_snapshot(tree, SessionTimestamp(crate::testing::NOW)),
        );
        let _ = asked(&mut replies);
        (rt, replies)
    }

    #[test]
    fn the_band_follows_a_subagents_trail_with_where_it_works_and_its_branch() {
        let tree = tree();
        let (rt, _replies) = r_open(&tree);

        assert_eq!(text_of(&rt, "band-trail-0"), "Balance the books");
        assert_eq!(text_of(&rt, "band-title"), "Survey the ledger");
        assert_eq!(text_of(&rt, "band-remote"), "studio");
        assert_eq!(text_of(&rt, "band-workspace"), "ledger");
        assert_eq!(
            text_of(&rt, "band-checkout-state"),
            "ledger-audit (worktree)"
        );
        assert!(find(&rt, "band-unreachable").is_none());
        in_order(
            &rt,
            &[
                "band-trail-0",
                "band-title",
                "band-remote",
                "band-workspace",
                "band-checkout",
            ],
        );
    }

    #[test]
    fn the_band_reads_a_remote_subagents_branch_from_its_own_server_beside_the_landing() {
        let tree = tree();
        let (mut rt, mut replies) = opened_on_p(&tree);
        press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
        hand_attached(
            &mut rt,
            tree.r_ref(),
            r_snapshot(&tree, SessionTimestamp(crate::testing::NOW)),
        );
        let _ = asked(&mut replies);
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
        assert!(
            rt.state.catalog_origins().contains(&studio()),
            "the window keeps studio's catalog, which says how R's Worktree stands, while the Landing stands on this machine"
        );
        assert!(find(&rt, "band-checkout").is_none(), "nothing read yet");

        let reading = |branch: &str| {
            ManagedEvent::CheckoutStateChanged(shaman_protocol::CheckoutStateChanged {
                checkout_id: r_worktree().id,
                checkout_state: Some(shaman_protocol::CheckoutSummary {
                    association: r_worktree(),
                    revision: Some(shaman_protocol::CheckoutRevision::Branch {
                        name: branch.to_owned(),
                        commit: None,
                    }),
                    availability: shaman_protocol::SourceControlAvailability::Available,
                }),
            })
        };
        // This machine's Server reading a Worktree of the same id says nothing of R's.
        land(&mut rt, server(reading("local-branch")));
        settle(&mut rt);
        assert!(find(&rt, "band-checkout").is_none());
        // studio's catalog says how R's stands.
        hand(
            &mut rt,
            RuntimeEvent::Catalog {
                origin: studio(),
                event: reading("ledger-audit"),
            },
        );
        settle(&mut rt);
        assert_eq!(
            text_of(&rt, "band-checkout-state"),
            "ledger-audit (worktree)"
        );
    }

    #[test]
    fn the_subagent_bar_keeps_its_place_out_reads_its_posture_and_counts_what_is_queued() {
        let tree = tree();
        let (rt, _replies) = r_open(&tree);

        assert_eq!(text_of(&rt, SUBAGENT_BAR_NAME_KEY), "Scout");
        let standing = text_of(&rt, SUBAGENT_BAR_STANDING_KEY);
        assert!(
            standing.starts_with("Working · ") && standing.ends_with(" · 2 queued"),
            "standing: {standing:?}"
        );
        assert_eq!(
            text_of(&rt, SUBAGENT_BAR_POSTURE_KEY),
            shaman_client_model::model_picker::posture_plain_words(&r_posture())
        );
        let posture = element(&rt, SUBAGENT_BAR_POSTURE_KEY);
        assert_ne!(posture.role, "button", "the inherited posture is only read");
        let bar_texts: Vec<String> = crate::testing::within(&rt, SUBAGENT_BAR_KEY)
            .into_iter()
            .filter_map(|element| element.text)
            .collect();
        assert!(
            !bar_texts
                .iter()
                .any(|text| text.contains("ledger") || text.contains("studio")),
            "the bar names no place: {bar_texts:?}"
        );
        assert!(find(&rt, SUBAGENT_BAR_STOP_KEY).is_some());
        assert!(find(&rt, SUBAGENT_BAR_BACK_KEY).is_some());
    }

    #[test]
    fn while_its_remote_does_not_answer_the_band_says_so_and_the_bar_stills() {
        let tree = tree();
        let (mut rt, _replies) = r_open(&tree);
        rt.update(|window, _| fixtures::mark_unreachable(window, studio()));
        hand(&mut rt, RuntimeEvent::GraceElapsed(studio()));
        settle(&mut rt);

        assert_eq!(text_of(&rt, "band-unreachable"), "unreachable");
        in_order(&rt, &["band-remote", "band-unreachable", "band-workspace"]);
        assert!(
            text_of(&rt, UNREACHABLE_LINE_TEXT_KEY).starts_with("studio"),
            "the banner stands above the bar"
        );
        assert_eq!(
            text_of(&rt, SUBAGENT_BAR_STANDING_KEY),
            "Working · 2 queued",
            "its timer stops"
        );
        assert!(
            rt.accessibility_tree()
                .nodes
                .iter()
                .find(|(_, node)| node.author_id() == Some(SUBAGENT_BAR_STOP_KEY))
                .is_some_and(|(_, node)| node.is_disabled()),
            "Stop stands disabled"
        );
        // P, on this machine, stays live: the Landing and the Sidebar's row are this machine's.
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    }

    #[test]
    fn trying_its_remote_again_from_the_banner_says_it_is_trying_that_remote() {
        use crate::unreachable::{TRY_AGAIN, TRYING, UNREACHABLE_ACTION_KEY};

        let tree = tree();
        let (mut rt, mut replies) = r_open(&tree);
        rt.update(|window, _| fixtures::mark_unreachable(window, studio()));
        hand(&mut rt, RuntimeEvent::GraceElapsed(studio()));
        settle(&mut rt);
        assert_eq!(text_of(&rt, UNREACHABLE_ACTION_KEY), TRY_AGAIN);

        press(&mut rt, UNREACHABLE_ACTION_KEY);
        settle(&mut rt);

        let asks = asked(&mut replies);
        assert!(
            asks.iter().any(|ask| matches!(
                ask,
                Ask::Runtime(RuntimeRequest::RetryCatalogOrigin(request))
                    if request.origin() == &studio()
            )),
            "Try again retries studio: {asks:?}"
        );
        assert_eq!(
            text_of(&rt, UNREACHABLE_ACTION_KEY),
            TRYING,
            "the banner follows the retry of R's Remote, though the Landing stands on this machine"
        );
        assert_eq!(rt.state.model.landing_origin(), &Origin::Local);
    }

    #[test]
    fn a_subagents_interventions_are_hidden_while_its_remote_does_not_answer() {
        let tree = tree();
        let (mut rt, mut replies) = opened_on_p(&tree);
        press(&mut rt, &crate::aside::entry_key(&tree.r_ref()));
        let mut snapshot = r_snapshot(&tree, SessionTimestamp(crate::testing::NOW));
        let turn = snapshot.turns[0].id;
        fixtures::pending_approval(
            &mut snapshot,
            turn,
            shaman_protocol::ApprovalSubject::Command {
                command: "cargo test".to_owned(),
                cwd: None,
                actions: Vec::new(),
            },
            None,
            None,
        );
        hand_attached(&mut rt, tree.r_ref(), snapshot);
        rt.update(|window, _| {
            window.present_intervention_if_unblocked();
        });
        settle(&mut rt);
        let _ = asked(&mut replies);
        assert!(find(&rt, crate::approval::APPROVAL_PANEL_KEY).is_some());

        rt.update(|window, _| fixtures::mark_unreachable(window, studio()));
        hand(&mut rt, RuntimeEvent::GraceElapsed(studio()));
        settle(&mut rt);
        assert!(
            find(&rt, crate::approval::APPROVAL_PANEL_KEY).is_none(),
            "its Approval waits unseen while studio does not answer"
        );
        assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
    }

    #[test]
    fn a_peer_owned_subagent_opened_directly_says_whose_it_is_and_offers_no_way_back() {
        let tree = tree();
        let Opened { mut rt, .. } = Opening::new().open();
        let mut replies = running(&mut rt);
        // On the Server serving it, studio's own window, R is a Session of this machine's.
        let here = SessionReference::new(Origin::Local, tree.r);
        rt.update({
            let here = here.clone();
            move |window, _| window.open_tree_entry(here)
        });
        let mut snapshot = r_snapshot(&tree, SessionTimestamp(crate::testing::NOW));
        snapshot.session.checkout = None;
        hand_attached(&mut rt, here.clone(), snapshot);
        let _ = asked(&mut replies);

        assert_eq!(text_of(&rt, "band-from-peer"), "from laptop");
        let crumb = element(&rt, "band-from-peer");
        assert_ne!(crumb.role, "button", "the crumb opens nothing");
        assert!(find(&rt, "band-trail-0").is_none());
        in_order(&rt, &["band-from-peer", "band-title", "band-workspace"]);

        assert!(find(&rt, SUBAGENT_BAR_KEY).is_some());
        assert_eq!(
            text_of(&rt, SUBAGENT_BAR_NAME_KEY),
            "Scout",
            "named as the Peer's Delegation named it"
        );
        assert!(text_of(&rt, SUBAGENT_BAR_STANDING_KEY).starts_with("Working"));
        assert!(find(&rt, SUBAGENT_BAR_STOP_KEY).is_some());
        assert!(find(&rt, SUBAGENT_BAR_BACK_KEY).is_none(), "no Back");
        assert!(find(&rt, SUBAGENT_BAR_SUBAGENTS_KEY).is_none());
        assert!(find(&rt, "composer").is_none());

        // Esc goes nowhere.
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        settle(&mut rt);
        assert_eq!(rt.state.model.open().route(), Some(&here));
    }
}

mod picker {
    use shaman_client_model::entrance::ClientTransition;

    use super::*;
    use crate::subagent::{
        picker_not_paired_key, picker_place_key, picker_row_key, picker_stop_key,
    };
    use crate::testing::{element, find, said_by, text_of, within};

    fn picker_on_p(tree: &Tree) -> (Runtime<Window>, Replies<crate::run::Desktop>) {
        let (mut rt, replies) = opened_on_p(tree);
        rt.update(|window, _| {
            window.open_subagent_picker();
        });
        settle(&mut rt);
        (rt, replies)
    }

    #[test]
    fn the_picker_names_where_an_entry_works_where_it_differs_from_its_spawner() {
        let tree = tree();
        let (rt, _replies) = picker_on_p(&tree);

        let r = tree.r_ref();
        assert_eq!(
            text_of(&rt, &format!("{}-remote", picker_place_key(&r))),
            "studio"
        );
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", picker_place_key(&r))),
            "ledger"
        );
        let icons: Vec<String> = within(&rt, &picker_place_key(&r))
            .into_iter()
            .filter_map(|element| element.text)
            .collect();
        assert!(
            icons.contains(&shaman_icons::MONITOR.to_string())
                && icons.contains(
                    &shaman_icons::glyph("md-book_open_variant")
                        .unwrap()
                        .to_string()
                ),
            "the Remote's and the Workspace's Icons stand beside their names: {icons:?}"
        );
        assert!(
            element(&rt, &picker_row_key(&r))
                .label
                .is_some_and(|label| label.contains("studio · ledger")),
            "its place is said too"
        );
        // C, beneath R, works where R does.
        assert!(find(&rt, &picker_row_key(&tree.c_ref())).is_some());
        assert!(find(&rt, &picker_place_key(&tree.c_ref())).is_none());
    }

    #[test]
    fn the_picker_stops_a_reachable_remote_subagent_on_its_own_server() {
        let tree = tree();
        let (mut rt, mut replies) = picker_on_p(&tree);
        press(&mut rt, &picker_stop_key(&tree.r_ref()));
        let interrupts: Vec<SessionReference> = asked(&mut replies)
            .into_iter()
            .filter_map(|ask| match ask {
                Ask::Model(ClientTransition::InterruptSession { session }) => Some(session),
                _ => None,
            })
            .collect();
        assert_eq!(interrupts, vec![tree.r_ref()]);
    }

    #[test]
    fn the_picker_says_an_unpaired_entry_cannot_be_reached_and_leaves_out_one_not_answering() {
        let tree = tree();
        let (mut rt, _replies) = picker_on_p(&tree);
        let u = SessionReference::new(Origin::Remote("attic".to_owned()), tree.u);
        let row = picker_row_key(&u);
        assert_eq!(
            text_of(&rt, &format!("{}-remote", picker_place_key(&u))),
            "attic"
        );
        assert_eq!(
            text_of(&rt, &format!("{}-workspace", picker_place_key(&u))),
            "boxes",
            "it keeps its place"
        );
        assert_eq!(
            text_of(&rt, &picker_not_paired_key(&u)),
            "not paired with attic"
        );
        let said = said_by(&rt, &row).unwrap_or_default();
        assert!(
            !said.contains("claude-sonnet"),
            "a Subagent this Client cannot reach names no Model, saying why in its stead: {said:?}"
        );
        assert_eq!(
            element(&rt, &row).label.as_deref(),
            Some("Archivist, attic · boxes, not paired with attic, Dust the attic")
        );
        assert!(
            find(&rt, &picker_stop_key(&u)).is_none(),
            "nothing stops it"
        );
        press(&mut rt, &row);
        assert_eq!(
            rt.state.model.open().route(),
            Some(&tree.p_ref()),
            "nor opens it"
        );

        let n = SessionReference::new(studio(), tree.n);
        assert!(
            find(&rt, &picker_row_key(&n)).is_none(),
            "a Subagent whose Remote does not answer is left out"
        );
    }
}
