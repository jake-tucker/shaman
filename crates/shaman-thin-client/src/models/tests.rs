use serde_json::json;
use shaman_protocol::{ModelCatalog, PeerGrant, PeerGrantPreset, PostureCeiling};

use super::*;
use crate::providers::UNCATALOGUED;

fn effort(default: &str) -> serde_json::Value {
    json!({
        "id": "effort",
        "label": "Effort",
        "description": null,
        "role": "reasoning_effort",
        "kind": {
            "type": "select",
            "default": default,
            "choices": [
                {"id": "medium", "label": "medium", "description": null,
                 "availability": "available"},
                {"id": "high", "label": "high", "description": null,
                 "availability": "available"},
                {"id": "max", "label": "max", "description": null,
                 "availability": "unavailable"}
            ]
        }
    })
}

fn model(provider: &str, id: &str, name: &str, options: serde_json::Value) -> serde_json::Value {
    json!({
        "provider": provider,
        "id": id,
        "display_name": name,
        "description": "",
        "is_default": false,
        "availability": "available",
        "details": serde_json::to_value(shaman_protocol::ModelDetails::default()).unwrap(),
        "options": options
    })
}

/// A catalog of three Providers: Claude, with Fable 5.2, whose effort is
/// chosen and which may be made fast, and Haiku 5.5, which has no options;
/// Codex, with one Model that can be chosen and one that cannot; and Copilot,
/// which is not signed in.
fn catalog() -> ModelCatalog {
    let mut fable = model(
        "claude",
        "fable",
        "Fable 5.2",
        json!([
            {"id": "fast", "label": "Fast", "description": null, "role": "speed",
             "kind": {"type": "toggle", "default": false}},
            effort("high"),
            {"id": "later", "label": "Later", "description": null, "role": "other",
             "kind": {"type": "dial", "default": 3}}
        ]),
    );
    fable["description"] = json!("Most capable, for long and hard work");
    fable["details"]["price_category"] = json!("high");
    fable["details"]["context_window_tokens"] = json!(1_000_000);
    let mut haiku = model("claude", "haiku", "Haiku 5.5", json!([]));
    haiku["details"]["context_window_tokens"] = json!(200_000);
    let mut retired = model("codex", "retired", "GPT-4", json!([]));
    retired["availability"] = json!("unavailable");
    serde_json::from_value(json!({
        "providers": [
            {"provider": "claude", "display_name": "Claude", "status": {"state": "fresh"},
             "models": [fable, haiku]},
            {"provider": "codex", "display_name": "Codex", "status": {"state": "fresh"},
             "models": [model("codex", "gpt", "GPT-5.2 Codex", json!([effort("medium")])), retired]},
            {"provider": "copilot", "display_name": "Copilot",
             "status": {"state": "unavailable", "reason": "not_signed_in",
                        "message": "Copilot is not signed in", "fix": "run `copilot login`"},
             "models": [model("copilot", "sonnet", "Sonnet 5.5", json!([]))]}
        ]
    }))
    .expect("a Model Catalog")
}

fn selection(provider: &str, model: &str, options: serde_json::Value) -> AgentSelection {
    serde_json::from_value(json!({"provider": provider, "model": model, "options": options}))
        .expect("an Agent Selection")
}

fn fable(effort: &str, fast: bool) -> AgentSelection {
    selection(
        "claude",
        "fable",
        json!([
            {"id": "fast", "value": {"type": "toggle", "enabled": fast}},
            {"id": "effort", "value": {"type": "select", "choice": effort}}
        ]),
    )
}

fn haiku() -> AgentSelection {
    selection("claude", "haiku", json!([]))
}

fn codex(effort: &str) -> AgentSelection {
    selection(
        "codex",
        "gpt",
        json!([{"id": "effort", "value": {"type": "select", "choice": effort}}]),
    )
}

/// What a Server that limits nothing lets this phone do.
fn unlimited() -> RemoteAccess {
    RemoteAccess::unnamed(None)
}

/// What a Server whose own Agent is Fable 5.2 at high offers.
fn offer() -> Offer {
    Offer::of(
        Some(&NewSessionAgent::Agent(fable("high", false))),
        &Providers::of(catalog()),
        &unlimited(),
    )
    .expect("an Agent to choose")
}

fn choosing<'a>(chosen: Option<&'a AgentSelection>, recents: &'a [AgentSelection]) -> Choosing<'a> {
    Choosing {
        chosen,
        recents,
        query: "",
    }
}

/// Each tile as its name, its detail and whether it is chosen.
fn tiles(selector: &ModelSelector) -> Vec<(&str, &str, bool)> {
    selector
        .tiles
        .iter()
        .map(|tile| (tile.name.as_str(), tile.detail.as_str(), tile.chosen))
        .collect()
}

#[test]
fn with_nothing_chosen_nothing_stands_where_the_server_names_no_agent_or_its_catalog_is_not_in_hand()
 {
    let models = Providers::of(catalog());
    let opus = NewSessionAgent::Agent(selection("claude", "opus", json!([])));
    for (agent, why) in [
        (None, "it has yet to say"),
        (Some(&NewSessionAgent::NoAgent), "it names none"),
        (Some(&opus), "its catalog does not list its own Model"),
    ] {
        let offer = Offer::of(agent, &models, &unlimited()).expect("a catalog");
        assert_eq!(offer.selector(choosing(None, &[haiku()])), None, "{why}");
        assert_eq!(offer.standing(None), None, "{why}");
        // What was chosen elsewhere and is offered here is begun with all the
        // same, and so it stands.
        let selector = offer
            .selector(choosing(Some(&haiku()), &[]))
            .expect("a selector");
        assert_eq!(tiles(&selector), [("Haiku 5.5", "Claude", true)], "{why}");
        assert_eq!(offer.named(Some(&haiku())), Some(haiku()));
    }
    let own = NewSessionAgent::Agent(fable("high", false));
    assert_eq!(
        Offer::of(Some(&own), &UNCATALOGUED, &unlimited()),
        None,
        "no catalog names what there is to choose"
    );
}

/// What a Server offers whose Provider of the Model chosen has yet to list
/// its Models, standing as `status` says.
fn unlisted(status: serde_json::Value, own: Option<AgentSelection>) -> Offer {
    let mut catalog = serde_json::to_value(catalog()).unwrap();
    catalog["providers"][1]["models"] = json!([]);
    catalog["providers"][1]["status"] = status;
    Offer::of(
        own.map(NewSessionAgent::Agent).as_ref(),
        &Providers::of(serde_json::from_value(catalog).unwrap()),
        &unlimited(),
    )
    .expect("a catalog")
}

#[test]
fn a_model_not_known_to_be_offered_waits_and_gives_way_to_none_in_silence() {
    let chosen = codex("high");
    for own in [Some(fable("high", false)), None] {
        for (status, waits) in [
            (json!({"state": "refreshing"}), Waits::Loading),
            (
                json!({"state": "failed", "message": "Codex did not answer"}),
                Waits::Unread("Codex did not answer".to_owned()),
            ),
        ] {
            let offer = unlisted(status, own.clone());
            assert_eq!(super::waits(Some(&chosen), Some(&offer), None), Some(waits));
            assert_eq!(super::waits(None, Some(&offer), None), None);
            assert_eq!(offer.standing(Some(&chosen)), None);
            let selector = offer
                .selector(choosing(Some(&chosen), &[haiku()]))
                .expect("another can be chosen");
            assert!(tiles(&selector).iter().all(|tile| !tile.2), "none stands");
            assert_eq!(selector.tiles.len(), 1 + usize::from(own.is_some()));
            let another = offer.choosing_model("claude/haiku", Some(&chosen));
            assert_eq!(another.expect("chosen"), Some(haiku()));
        }
    }
    let disabled = unlisted(json!({"state": "disabled"}), Some(fable("high", false)));
    assert_eq!(super::waits(Some(&chosen), Some(&disabled), None), None);
    assert_eq!(
        disabled.standing(Some(&chosen)),
        Some(fable("high", false)),
        "known not to be offered"
    );
}

#[test]
fn the_servers_own_agent_stands_first_and_chosen_then_the_ones_most_recently_begun_with() {
    let recents = [
        codex("high"),
        fable("high", false),
        haiku(),
        codex("medium"),
    ];
    let selector = offer()
        .selector(choosing(None, &recents))
        .expect("a selector");
    assert_eq!(
        tiles(&selector),
        [
            ("Fable 5.2", "Claude · high · default", true),
            ("GPT-5.2 Codex", "Codex · high", false),
            ("Haiku 5.5", "Claude", false),
        ],
        "three at most, the Server's own once"
    );
    assert_eq!(
        selector.tiles[0].glyph,
        shaman_icons::provider_glyph("claude").map(String::from)
    );
    assert_eq!(selector.other, "Other model");
}

#[test]
fn a_recent_the_catalog_no_longer_offers_stands_as_no_tile() {
    let recents = [
        selection("claude", "opus", json!([])),
        selection("codex", "retired", json!([])),
        selection("copilot", "sonnet", json!([])),
        codex("max"),
        fable("turbo", false),
        haiku(),
    ];
    assert_eq!(
        tiles(
            &offer()
                .selector(choosing(None, &recents))
                .expect("a selector")
        ),
        [
            ("Fable 5.2", "Claude · high · default", true),
            ("Haiku 5.5", "Claude", false),
        ]
    );
}

#[test]
fn a_tile_chooses_its_model_and_its_options_together_and_the_servers_own_names_none() {
    let offer = offer();
    let recents = [fable("medium", true)];
    let selector = offer
        .selector(choosing(None, &recents))
        .expect("a selector");
    assert_eq!(
        tiles(&selector)[1],
        ("Fable 5.2", "Claude · Fast · medium", false)
    );

    let chosen = offer
        .tile(&selector.tiles[1].id, choosing(None, &recents))
        .expect("chosen");
    assert_eq!(chosen, Some(fable("medium", true)));
    let selector = offer
        .selector(choosing(chosen.as_ref(), &recents))
        .expect("a selector");
    assert_eq!(
        tiles(&selector)
            .iter()
            .map(|tile| tile.2)
            .collect::<Vec<_>>(),
        [false, true]
    );

    assert_eq!(
        offer
            .tile(&selector.tiles[0].id, choosing(chosen.as_ref(), &recents))
            .expect("chosen"),
        None,
        "left to the Server, which gives its own"
    );
    assert!(matches!(
        offer.tile("claude/opus", choosing(None, &recents)),
        Err(ActError::Gone { .. })
    ));
}

#[test]
fn a_model_chosen_in_the_sheet_stands_second_among_the_tiles_at_once_with_its_own_options() {
    let offer = offer();
    let recents = [haiku(), codex("high")];
    let chosen = offer
        .choosing_model("codex/gpt", None)
        .expect("chosen")
        .expect("another than the Server's own");
    assert_eq!(chosen, codex("medium"), "each option at its own value");
    let selector = offer
        .selector(choosing(Some(&chosen), &recents))
        .expect("a selector");
    assert_eq!(
        tiles(&selector),
        [
            ("Fable 5.2", "Claude · high · default", false),
            ("GPT-5.2 Codex", "Codex · medium", true),
            ("Haiku 5.5", "Claude", false),
        ]
    );

    // Chosen again, a Model keeps what its options were set to.
    let set = offer
        .setting(Some(&chosen), "effort", OptionSet::Choice("high"))
        .expect("set")
        .expect("another than the Server's own");
    assert_eq!(
        offer.choosing_model("codex/gpt", Some(&set)).expect("kept"),
        Some(codex("high"))
    );
    // The Server's own Model, chosen in the sheet, is the Server's own
    // combination again: nothing is chosen, as by its tile.
    assert_eq!(
        offer
            .choosing_model("claude/fable", Some(&chosen))
            .expect("chosen"),
        None
    );
}

#[test]
fn a_model_that_cannot_be_chosen_is_refused_saying_why() {
    let offer = offer();
    let Err(ActError::Invalid { message }) = offer.choosing_model("codex/retired", None) else {
        panic!("an unavailable Model was chosen");
    };
    assert_eq!(message, "Unavailable");
    let Err(ActError::Invalid { message }) = offer.choosing_model("copilot/sonnet", None) else {
        panic!("a Model of a Provider that cannot be used was chosen");
    };
    assert_eq!(message, "Copilot is not signed in");
    assert!(matches!(
        offer.choosing_model("claude/opus", None),
        Err(ActError::Gone { .. })
    ));
}

#[test]
fn the_sheet_lists_every_providers_models_with_what_the_catalog_says_of_each() {
    let sheet = offer()
        .selector(choosing(Some(&haiku()), &[]))
        .expect("a selector")
        .sheet;
    assert_eq!(
        sheet
            .providers
            .iter()
            .map(|section| (
                section.name.as_str(),
                section
                    .models
                    .iter()
                    .map(|row| row.name.as_str())
                    .collect::<Vec<_>>()
            ))
            .collect::<Vec<_>>(),
        [
            ("Claude", vec!["Fable 5.2", "Haiku 5.5"]),
            ("Codex", vec!["GPT-5.2 Codex", "GPT-4"]),
            ("Copilot", vec!["Sonnet 5.5"]),
        ]
    );
    assert_eq!(
        sheet.providers[0].glyph,
        shaman_icons::provider_glyph("claude").map(String::from)
    );
    assert_eq!(
        sheet.providers[0].models[0],
        ModelRow {
            id: "claude/fable".to_owned(),
            name: "Fable 5.2".to_owned(),
            line: Some("Most capable, for long and hard work".to_owned()),
            facts: Some("$$$ · 1M".to_owned()),
            chosen: false,
            available: true,
        }
    );
    assert_eq!(
        sheet.providers[0].models[1],
        ModelRow {
            id: "claude/haiku".to_owned(),
            name: "Haiku 5.5".to_owned(),
            line: None,
            facts: Some("200K".to_owned()),
            chosen: true,
            available: true,
        }
    );
    let codex = &sheet.providers[1].models;
    assert_eq!(codex[0].facts, None, "the catalog says neither");
    assert_eq!(
        (codex[1].line.as_deref(), codex[1].available),
        (Some("Unavailable"), false),
        "why it cannot be chosen, in the line's place"
    );
    assert_eq!(
        (
            sheet.providers[2].models[0].line.as_deref(),
            sheet.providers[2].models[0].available
        ),
        (Some("Copilot is not signed in"), false)
    );
    assert_eq!(sheet.title, "Model");
    assert_eq!(sheet.nothing, None);
    assert_eq!(sheet.search, "Models");
}

#[test]
fn the_sheet_is_searched_by_the_name_of_a_model_or_of_its_provider() {
    let offer = offer();
    let names = |query: &str| {
        let sheet = offer
            .selector(Choosing {
                query,
                ..Choosing::default()
            })
            .expect("a selector")
            .sheet;
        (
            sheet
                .providers
                .into_iter()
                .flat_map(|section| section.models)
                .map(|row| row.name)
                .collect::<Vec<_>>(),
            sheet.nothing,
        )
    };
    assert_eq!(names(" gpt-5 "), (vec!["GPT-5.2 Codex".to_owned()], None));
    assert_eq!(
        names("CLAUDE"),
        (vec!["Fable 5.2".to_owned(), "Haiku 5.5".to_owned()], None)
    );
    assert_eq!(
        names("llama"),
        (Vec::new(), Some("No models match".to_owned()))
    );
}

#[test]
fn the_options_of_the_model_chosen_stand_at_the_sheets_foot_but_those_of_a_kind_not_known() {
    let offer = offer();
    let choice = |id: &str, available: bool| ModelOptionChoiceRow {
        id: id.to_owned(),
        label: id.to_owned(),
        available,
    };
    assert_eq!(
        offer
            .selector(Choosing::default())
            .expect("a selector")
            .sheet
            .options,
        [
            ModelOptionRow {
                id: "effort".to_owned(),
                label: "Effort".to_owned(),
                control: ModelOptionControl::Select {
                    choices: vec![
                        choice("medium", true),
                        choice("high", true),
                        choice("max", false)
                    ],
                    chosen: "high".to_owned(),
                },
                why_not_allowed: None,
            },
            ModelOptionRow {
                id: "fast".to_owned(),
                label: "Fast".to_owned(),
                control: ModelOptionControl::Toggle { on: false },
                why_not_allowed: None,
            },
        ],
        "in the order every option picker lists them"
    );
    assert_eq!(
        offer
            .selector(choosing(Some(&haiku()), &[]))
            .expect("a selector")
            .sheet
            .options,
        []
    );
}

#[test]
fn an_option_set_changes_what_is_chosen_and_one_not_offered_is_refused() {
    let offer = offer();
    let fast = offer
        .setting(None, "fast", OptionSet::Toggle(true))
        .expect("turned on")
        .expect("another than the Server's own");
    assert_eq!(fast, fable("high", true), "from the Server's own");
    let medium = offer
        .setting(Some(&fast), "effort", OptionSet::Choice("medium"))
        .expect("chosen")
        .expect("another than the Server's own");
    assert_eq!(medium, fable("medium", true));
    assert_eq!(
        tiles(
            &offer
                .selector(choosing(Some(&medium), &[]))
                .expect("a selector")
        ),
        [
            ("Fable 5.2", "Claude · high · default", false),
            ("Fable 5.2", "Claude · Fast · medium", true),
        ]
    );
    // Set back to the Server's own, nothing is chosen, as by its tile: a
    // Session begun then names no Agent.
    let back = offer
        .setting(Some(&fast), "fast", OptionSet::Toggle(false))
        .expect("turned off");
    assert_eq!(back, None);
    assert_eq!(
        tiles(
            &offer
                .selector(choosing(back.as_ref(), &[]))
                .expect("a selector")
        ),
        [("Fable 5.2", "Claude · high · default", true)]
    );

    for refused in [
        offer.setting(None, "effort", OptionSet::Choice("max")),
        offer.setting(None, "effort", OptionSet::Choice("turbo")),
        offer.setting(None, "effort", OptionSet::Toggle(true)),
        offer.setting(None, "later", OptionSet::Choice("3")),
        offer.setting(None, "verbosity", OptionSet::Choice("terse")),
    ] {
        assert!(matches!(refused, Err(ActError::Gone { .. })), "{refused:?}");
    }
}

#[test]
fn what_was_chosen_and_is_no_longer_offered_gives_way_to_the_servers_own() {
    let offer = offer();
    let gone = selection("claude", "opus", json!([]));
    assert_eq!(offer.named(Some(&gone)), None);
    assert_eq!(offer.standing(Some(&gone)), Some(fable("high", false)));
    assert_eq!(offer.named(Some(&haiku())), Some(haiku()));
    assert_eq!(offer.named(None), None, "nothing chosen names nothing");
}

#[test]
fn a_model_chosen_elsewhere_is_kept_without_the_options_it_does_not_have_here() {
    let offer = offer();
    let elsewhere = selection(
        "codex",
        "gpt",
        json!([
            {"id": "effort", "value": {"type": "select", "choice": "high"}},
            {"id": "fast", "value": {"type": "toggle", "enabled": true}}
        ]),
    );
    assert_eq!(offer.named(Some(&elsewhere)), Some(codex("high")));
    assert_eq!(offer.standing(Some(&elsewhere)), Some(codex("high")));
    assert_eq!(
        tiles(
            &offer
                .selector(choosing(Some(&elsewhere), &[]))
                .expect("a selector")
        ),
        [
            ("Fable 5.2", "Claude · high · default", false),
            ("GPT-5.2 Codex", "Codex · high", true),
        ],
        "what stands is what begins"
    );
    // A choice it has but does not offer now leaves the Model its own.
    assert_eq!(
        offer.named(Some(&codex("max"))),
        Some(selection("codex", "gpt", json!([])))
    );
}

#[test]
fn a_combination_begun_with_stands_first_among_those_kept_once() {
    let offer = offer();
    let mut kept = vec![haiku(), codex("high")];
    offer.used(&mut kept, codex("high"));
    assert_eq!(kept, [codex("high"), haiku()]);
    for effort in 0..12 {
        offer.used(&mut kept, codex(&effort.to_string()));
    }
    assert_eq!(kept.len(), 8, "no more are kept than could ever stand");
    assert_eq!(kept[0], codex("11"));
}

/// Fable 5.2 at high, as a Server spells it that also names the option of a
/// kind this build does not know.
fn fable_with_one_not_known() -> AgentSelection {
    selection(
        "claude",
        "fable",
        json!([
            {"id": "fast", "value": {"type": "toggle", "enabled": false}},
            {"id": "effort", "value": {"type": "select", "choice": "high"}},
            {"id": "later", "value": {"type": "dial", "turns": 3}}
        ]),
    )
}

#[test]
fn an_option_set_takes_where_the_servers_own_names_one_of_a_kind_not_known() {
    let offer = Offer::of(
        Some(&NewSessionAgent::Agent(fable_with_one_not_known())),
        &Providers::of(catalog()),
        &unlimited(),
    )
    .expect("an Agent to choose");
    let fast = offer
        .setting(None, "fast", OptionSet::Toggle(true))
        .expect("turned on")
        .expect("another than the Server's own");
    assert_eq!(
        offer.named(Some(&fast)),
        Some(fable("high", true)),
        "it stands, the option not known left to the Server"
    );
    assert_eq!(
        tiles(
            &offer
                .selector(choosing(Some(&fast), &[]))
                .expect("a selector")
        ),
        [
            ("Fable 5.2", "Claude · high · default", false),
            ("Fable 5.2", "Claude · Fast · high", true),
        ]
    );
}

#[test]
fn a_combination_spelled_another_way_is_kept_once() {
    let offer = offer();
    let mut kept = vec![haiku()];
    // Fast left out is Fast at its own value, off.
    let short = selection(
        "claude",
        "fable",
        json!([{"id": "effort", "value": {"type": "select", "choice": "medium"}}]),
    );
    offer.used(&mut kept, fable("medium", false));
    offer.used(&mut kept, short.clone());
    assert_eq!(kept, [short, haiku()]);
    offer.used(&mut kept, fable_with_one_not_known());
    assert_eq!(
        kept[0],
        fable("high", false),
        "kept without the option of a kind not known"
    );
}

/// A catalog of one ACP Provider, whose Pro offers a mode by a menu and
/// another by a switch beside its effort, and whose Flash offers none.
fn acp() -> Providers {
    let pro = model(
        "gemini",
        "pro",
        "Gemini 3 Pro",
        json!([
            {"id": "mode", "label": "Mode", "description": null, "role": "mode",
             "kind": {"type": "select", "default": "ask", "choices": [
                {"id": "ask", "label": "Ask", "description": null, "availability": "available"},
                {"id": "yolo", "label": "YOLO", "description": null, "availability": "available"}
             ]}},
            {"id": "plan", "label": "Plan mode", "description": null, "role": "mode",
             "kind": {"type": "toggle", "default": false}},
            effort("medium")
        ]),
    );
    let catalog = serde_json::from_value(json!({
        "providers": [
            {"provider": "gemini", "display_name": "Gemini CLI", "status": {"state": "fresh"},
             "kind": "acp", "models": [pro, model("gemini", "flash", "Gemini 3 Flash", json!([]))]}
        ]
    }))
    .expect("an ACP Provider's Model Catalog");
    Providers::of(catalog)
}

/// Pro at `effort`, in the modes `modes` names.
fn pro(effort: &str, modes: serde_json::Value) -> AgentSelection {
    let mut options = modes.as_array().expect("options").clone();
    options.push(json!({"id": "effort", "value": {"type": "select", "choice": effort}}));
    selection("gemini", "pro", json!(options))
}

fn yolo(effort: &str) -> AgentSelection {
    pro(
        effort,
        json!([
            {"id": "mode", "value": {"type": "select", "choice": "yolo"}},
            {"id": "plan", "value": {"type": "toggle", "enabled": true}}
        ]),
    )
}

/// Pro at `effort`, naming no mode.
fn modeless(effort: &str) -> AgentSelection {
    pro(effort, json!([]))
}

/// What a Server whose own Agent is `own` offers a phone it holds to `grant`.
fn acp_offer(own: AgentSelection, grant: PeerGrant) -> Offer {
    Offer::of(
        Some(&NewSessionAgent::Agent(own)),
        &acp(),
        &RemoteAccess::new("desk", Some(grant)),
    )
    .expect("an Agent to choose")
}

fn held_to(ceiling: PostureCeiling) -> PeerGrant {
    PeerGrant::new(
        PeerGrantPreset::Full.capabilities().iter().copied(),
        ceiling,
    )
}

#[test]
fn below_unrestricted_nothing_that_stands_is_chosen_or_is_begun_with_names_a_mode() {
    for ceiling in [
        PostureCeiling::Ask,
        PostureCeiling::Routine,
        PostureCeiling::Contained,
        PostureCeiling::Unknown,
    ] {
        let offer = acp_offer(yolo("medium"), held_to(ceiling));
        let recents = [yolo("high"), modeless("high"), yolo("medium")];
        let selector = offer
            .selector(choosing(None, &recents))
            .expect("a selector");
        assert_eq!(
            tiles(&selector),
            [
                ("Gemini 3 Pro", "Gemini CLI · medium · default", true),
                ("Gemini 3 Pro", "Gemini CLI · high", false),
            ],
            "those told apart by a mode alone stand once, under {ceiling:?}"
        );
        let tile = offer
            .tile(&selector.tiles[1].id, choosing(None, &recents))
            .expect("chosen");
        assert_eq!(tile, Some(modeless("high")));

        // Chosen while a mode was allowed, it is judged as it is used.
        assert_eq!(offer.named(Some(&yolo("high"))), Some(modeless("high")));
        assert_eq!(offer.standing(Some(&yolo("high"))), Some(modeless("high")));
        assert_eq!(
            offer.named(Some(&yolo("medium"))),
            None,
            "told from the Server's own by its mode alone, it is left to the Server"
        );
        assert_eq!(offer.standing(None), Some(modeless("medium")));
        let high = offer.setting(Some(&yolo("medium")), "effort", OptionSet::Choice("high"));
        assert_eq!(high.expect("set"), Some(modeless("high")));
        let row = offer.choosing_model("gemini/pro", Some(&yolo("high")));
        assert_eq!(row.expect("chosen already"), Some(modeless("high")));
        let flash = offer.choosing_model("gemini/flash", None);
        assert!(flash.expect("chosen").is_some());
    }
}

#[test]
fn a_mode_below_unrestricted_stands_at_its_own_value_disabled_saying_why() {
    let offer = acp_offer(yolo("medium"), PeerGrantPreset::Operate.grant());
    let options = offer
        .selector(choosing(None, &[]))
        .expect("a selector")
        .sheet
        .options;
    let message = "Requires unrestricted access on desk".to_owned();
    let why = Some(message.clone());
    assert_eq!(
        options
            .iter()
            .map(|option| (option.label.as_str(), option.why_not_allowed.clone()))
            .collect::<Vec<_>>(),
        [
            ("Mode", why.clone()),
            ("Plan mode", why.clone()),
            ("Effort", None)
        ]
    );
    let ModelOptionControl::Select { choices, chosen } = &options[0].control else {
        panic!("a menu");
    };
    assert_eq!(chosen, "ask");
    assert!(choices.iter().all(|choice| !choice.available));
    assert_eq!(options[1].control, ModelOptionControl::Toggle { on: false });

    for (option, value) in [
        ("mode", OptionSet::Choice("ask")),
        ("plan", OptionSet::Toggle(true)),
    ] {
        assert_eq!(
            offer.setting(None, option, value),
            Err(ActError::Forbidden {
                message: message.clone()
            })
        );
    }
}

#[test]
fn a_remote_that_limits_nothing_or_is_too_old_to_say_takes_modes_as_any_option() {
    for access in [
        unlimited(),
        RemoteAccess::new("desk", Some(PeerGrantPreset::Full.grant())),
    ] {
        let own = NewSessionAgent::Agent(yolo("medium"));
        let offer = Offer::of(Some(&own), &acp(), &access).expect("an Agent to choose");
        let recents = [yolo("high")];
        let selector = offer
            .selector(choosing(None, &recents))
            .expect("a selector");
        assert_eq!(
            tiles(&selector),
            [
                (
                    "Gemini 3 Pro",
                    "Gemini CLI · YOLO · Plan mode · medium · default",
                    true
                ),
                (
                    "Gemini 3 Pro",
                    "Gemini CLI · YOLO · Plan mode · high",
                    false
                ),
            ]
        );
        assert!(
            selector
                .sheet
                .options
                .iter()
                .all(|option| option.why_not_allowed.is_none())
        );
        assert_eq!(offer.named(Some(&yolo("high"))), Some(yolo("high")));
        let ask = offer.setting(None, "mode", OptionSet::Choice("ask"));
        assert!(ask.expect("set").is_some());
    }
}

#[test]
fn a_mode_kept_while_it_was_allowed_is_kept_and_stands_again_once_it_is() {
    let limited = acp_offer(modeless("medium"), PeerGrantPreset::Operate.grant());
    let mut kept = vec![yolo("high")];
    limited.used(&mut kept, limited.standing(Some(&yolo("high"))).unwrap());
    assert_eq!(kept, [modeless("high"), yolo("high")]);
    assert_eq!(
        limited
            .selector(choosing(None, &kept))
            .expect("a selector")
            .tiles
            .len(),
        2
    );
    let full = acp_offer(modeless("medium"), PeerGrantPreset::Full.grant());
    assert_eq!(
        full.selector(choosing(None, &kept))
            .expect("a selector")
            .tiles
            .len(),
        3
    );
}

#[test]
fn a_beginning_is_held_to_what_is_taken_as_it_is_asked_for() {
    let limited = acp_offer(modeless("medium"), PeerGrantPreset::Operate.grant());
    let held = |agent: Option<AgentSelection>, used: AgentSelection| {
        let (mut agent, mut used) = (agent, used);
        limited.hold(&mut agent, Some(&mut used));
        (agent, used)
    };
    assert_eq!(
        held(Some(yolo("high")), yolo("high")),
        (Some(modeless("high")), modeless("high"))
    );
    assert_eq!(
        held(Some(yolo("medium")), yolo("medium")),
        (None, modeless("medium")),
        "nothing but the mode told it from the Server's own"
    );
    assert_eq!(held(None, yolo("medium")), (None, modeless("medium")));
    // What names no mode is the same creation, however often it is asked.
    assert_eq!(
        held(Some(modeless("medium")), modeless("medium")),
        (Some(modeless("medium")), modeless("medium"))
    );
}

#[test]
fn nothing_is_chosen_where_no_session_may_be_begun() {
    for grant in [
        PeerGrantPreset::Observe.grant(),
        PeerGrant::new([], PostureCeiling::Unrestricted),
    ] {
        let offer = Offer::of(
            Some(&NewSessionAgent::Agent(modeless("medium"))),
            &acp(),
            &RemoteAccess::new("desk", Some(grant)),
        );
        assert_eq!(offer, None);
    }
}
