//! Headless Rune tests for the Aside's Context & Cost section (B1) and Band fallback pill.

use std::cell::Cell;
use std::rc::Rc;

use rune::Runtime;
use shaman_client_model::context::ContextBreakdownRefusal;
use shaman_client_model::entrance::ClientTransition;
use shaman_client_model::events::SessionEvent;
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    AgentSelection, CacheWritePrice, ContextBreakdown, ContextFill, ContextItem, ContextPart,
    ContextSource, Cost, CostTotal, LapsePenalty, ModelId, Outlook, PromptCache, ProviderId,
    SessionReference, SessionSnapshot, SessionTimestamp,
};

use super::context::*;
use crate::fixtures;
use crate::testing::{
    NOW, Opening, asked, element, find, hand, land, press, running, settings, text_of,
};
use crate::window::{SessionClock, Window};

fn settle(rt: &mut Runtime<Window>) {
    rt.settle_all();
    rt.frame(0.0);
    for _ in 0..4 {
        rt.frame(0.25);
    }
}

fn open_session(
    now_cell: Rc<Cell<u64>>,
    build: impl FnOnce(&mut SessionSnapshot),
) -> (
    Runtime<Window>,
    Replies<crate::run::Desktop>,
    SessionReference,
) {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    land(&mut rt, settings(shaman_protocol::AppearanceMode::System));
    let _ = asked(&mut replies);
    rt.update(|w, _| {
        w.session_clock = SessionClock::at(now_cell);
    });
    let session = fixtures::session();
    let reference = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Draw the context view");
    build(&mut snapshot);
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    rt.frame(0.0);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: reference.clone(),
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut rt);
    (rt, replies, reference)
}

fn context_breakdown_requests(replies: &mut Replies<crate::run::Desktop>) -> Vec<uuid::Uuid> {
    asked(replies)
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadContextBreakdown { request_id, .. }) => {
                Some(request_id)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn aside_context_is_hidden_when_session_has_no_telemetry_and_renders_fill_and_cost_when_present() {
    let now = Rc::new(Cell::new(NOW));
    let (rt_empty, _, _) = open_session(now.clone(), |_| {});
    assert!(
        find(&rt_empty, ASIDE_CONTEXT_KEY).is_none(),
        "no empty context section before telemetry arrives"
    );
    assert!(find(&rt_empty, BAND_CONTEXT_PILL_KEY).is_none());

    let (rt, mut replies, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_usd(1.42).unwrap(),
            is_partial: false,
        });
        snap.own_cost = Some(CostTotal {
            cost: Cost::from_usd(0.48).unwrap(),
            is_partial: false,
        });
    });

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_HEADER_KEY), "Context");
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "27%");
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_COST_KEY), "Cost\n$0.48 ($1.42)");
    assert_eq!(
        element(&rt, ASIDE_CONTEXT_COST_KEY).label.as_deref(),
        Some("This session $0.48 · Subagents $0.94 · Total $1.42")
    );
    assert!(
        find(&rt, ASIDE_CONTEXT_DETAILS_KEY).is_none(),
        "Details (and Total token count) stay hidden by default"
    );
    assert!(
        find(&rt, BAND_CONTEXT_PILL_KEY).is_none(),
        "Band fallback pill stays hidden while the Aside is open"
    );
    assert!(
        context_breakdown_requests(&mut replies).is_empty(),
        "collapsed Aside does not eagerly ask ReadContextBreakdown"
    );
}

#[test]
fn expanding_details_shows_total_reads_breakdown_once_and_expands_source_items() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_usd(1.42).unwrap(),
            is_partial: false,
        });
    });
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "54.2K / 200K");
    assert!(
        find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_some(),
        "shows loading indicator while awaiting provider breakdown"
    );
    let requests = context_breakdown_requests(&mut replies);
    assert_eq!(requests.len(), 1, "asks ReadContextBreakdown once");
    let request_id = requests[0];

    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 54_200,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 3_400,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Instructions,
                        tokens: 14_800,
                        items: vec![
                            ContextItem {
                                label: "AGENTS.md".to_owned(),
                                tokens: 4_800,
                            },
                            ContextItem {
                                label: "CONTEXT.md".to_owned(),
                                tokens: 3_600,
                            },
                        ],
                    },
                ],
                reserved_tokens: Some(33_000),
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    assert!(find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_none());
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "54.2K / 200K");
    assert!(find(&rt, &part_row_key(0)).is_some());
    assert!(find(&rt, &part_row_key(1)).is_some());
    assert!(find(&rt, &capacity_row_key("Reserved")).is_some());
    assert!(find(&rt, &capacity_row_key("Free")).is_some());
    assert!(find(&rt, ASIDE_CONTEXT_COMPACT_KEY).is_some());

    // Source items are collapsed initially, then expand on press.
    assert!(find(&rt, &item_row_key(1, 0)).is_none());
    press(&mut rt, &part_row_key(1));
    settle(&mut rt);
    assert!(text_of(&rt, &item_row_key(1, 0)).contains("AGENTS.md"));
    assert!(text_of(&rt, &item_row_key(1, 1)).contains("CONTEXT.md"));

    // Collapsing and reopening with unchanged fill reuses cached breakdown without re-fetching.
    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    assert!(
        context_breakdown_requests(&mut replies).is_empty(),
        "reuses cached breakdown when context_fill has not changed"
    );
}

#[test]
fn unsupported_provider_shows_total_without_persistent_noise_and_does_not_reask() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 42_500,
            capacity_tokens: Some(128_000),
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_usd(0.84).unwrap(),
            is_partial: false,
        });
    });
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    let request_id = context_breakdown_requests(&mut replies)[0];

    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id,
            result: Err(ContextBreakdownRefusal::Unsupported),
        },
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "42.5K / 128K");
    assert!(find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_none());
    assert!(find(&rt, ASIDE_CONTEXT_ERROR_KEY).is_none());
    assert!(find(&rt, &part_row_key(0)).is_none());
    assert!(find(&rt, ASIDE_CONTEXT_COMPACT_KEY).is_some());

    // Closing and reopening does not ask again once Unsupported was reported for this session.
    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    assert!(context_breakdown_requests(&mut replies).is_empty());
}

#[test]
fn prompt_cache_badge_shows_tui_wording_tooltip_and_updates_when_clock_crosses_lapse() {
    let now = Rc::new(Cell::new(NOW));
    let lapses_at = NOW + 42_000;
    let (mut rt, _, _) = open_session(now.clone(), |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 176_000,
            capacity_tokens: Some(200_000),
        });
        snap.session.prompt_cache = Some(PromptCache {
            lapses_at: SessionTimestamp(lapses_at),
            written_in: None,
            written_by: ModelId::new("claude-opus-4-6"),
            lifetime_ms: Some(300_000),
            write_price: CacheWritePrice::Default,
            prompt_limit_tokens: None,
            lapse_penalty: Some(LapsePenalty::from_nano_usd(380_000_000)),
            compaction_due_at: None,
        });
    });

    // Final stretch: countdown badge + full TUI wording label/tooltip.
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_CACHE_KEY), "0:42");
    assert_eq!(
        element(&rt, ASIDE_CONTEXT_CACHE_KEY).label.as_deref(),
        Some("Prompt cache lapses in 0:42")
    );

    // Advance by one second: poll detects the changed countdown and redraws 0:41 with no external event.
    now.set(NOW + 1_000);
    rt.frame(0.0);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_CACHE_KEY), "0:41");

    // Move clock past lapse: switches to Cold warning badge + TUI lapsed penalty wording.
    now.set(lapses_at + 1_000);
    rt.frame(0.0);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_CACHE_KEY), "Cold +~$0.38");
    assert_eq!(
        element(&rt, ASIDE_CONTEXT_CACHE_KEY).label.as_deref(),
        Some("Prompt cache lapsed · next prompt costs ~$0.38 more")
    );
}

#[test]
fn unknown_capacity_shows_token_count_without_fabricated_fill_bar() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, _, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 18_400,
            capacity_tokens: None,
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_nano_usd(0),
            is_partial: true,
        });
    });

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "18.4K");
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_COST_KEY), "Cost\n$0.00");
    assert!(
        find(&rt, ASIDE_CONTEXT_BAR_KEY).is_none(),
        "unknown window omits the fill bar rather than fabricating a percentage"
    );

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "18.4K");
}

#[test]
fn closing_aside_shows_band_fallback_pill_and_pressing_it_reopens_aside() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, _, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_usd(1.42).unwrap(),
            is_partial: false,
        });
        snap.own_cost = Some(CostTotal {
            cost: Cost::from_usd(0.48).unwrap(),
            is_partial: false,
        });
    });

    assert!(rt.state.panes.aside.is_open());
    assert!(find(&rt, BAND_CONTEXT_PILL_KEY).is_none());

    // Close the Aside via the toolbar toggle.
    press(&mut rt, "aside-toggle");
    settle(&mut rt);
    assert!(!rt.state.panes.aside.is_open());
    assert_eq!(text_of(&rt, BAND_CONTEXT_FILL_KEY), "27%");
    assert_eq!(text_of(&rt, BAND_CONTEXT_COST_KEY), "$0.48 ($1.42)");

    // Pressing the Band fallback pill reopens the Aside and hides the pill again.
    press(&mut rt, BAND_CONTEXT_PILL_KEY);
    settle(&mut rt);
    assert!(rt.state.panes.aside.is_open());
    assert!(find(&rt, BAND_CONTEXT_PILL_KEY).is_none());
    assert!(find(&rt, ASIDE_CONTEXT_KEY).is_some());
}

#[test]
fn context_fill_change_refreshes_open_details_breakdown() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 50_000,
            capacity_tokens: Some(200_000),
        });
    });
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    let first_req = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: first_req,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 50_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![ContextPart {
                    source: ContextSource::Messages,
                    tokens: 50_000,
                    items: Vec::new(),
                }],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "25%");

    // Server updates context_fill after another turn.
    let mut updated = rt.state.model.open().snapshot().expect("snapshot").clone();
    updated.session.context_fill = Some(ContextFill {
        occupied_tokens: 100_000,
        capacity_tokens: Some(200_000),
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(updated))),
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "50%");
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "100K / 200K");
    assert!(
        find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_none(),
        "refreshing keeps existing breakdown rows instead of snapping to a loading spinner"
    );
    assert!(
        find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some(),
        "refreshing keeps the segmented bar instead of snapping to a solid fill bar"
    );
    assert!(find(&rt, &part_row_key(0)).is_some());
    assert_eq!(
        context_breakdown_requests(&mut replies).len(),
        1,
        "stale open Details refreshes breakdown automatically after context_fill changes"
    );
}

#[test]
fn failed_breakdown_shows_error_and_retry_reasks_once() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 40_000,
            capacity_tokens: Some(200_000),
        });
    });
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    let first_req = context_breakdown_requests(&mut replies)[0];

    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: first_req,
            result: Err(ContextBreakdownRefusal::Failed(
                "provider timed out".to_owned(),
            )),
        },
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_ERROR_KEY), "provider timed out");
    assert!(find(&rt, ASIDE_CONTEXT_RETRY_KEY).is_some());

    press(&mut rt, ASIDE_CONTEXT_RETRY_KEY);
    settle(&mut rt);
    assert!(find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_some());
    assert_eq!(context_breakdown_requests(&mut replies).len(), 1);
}

#[test]
fn compact_button_in_details_dispatches_session_compact_and_is_hidden_on_subagents() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, reference) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 120_000,
            capacity_tokens: Some(200_000),
        });
    });
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_COMPACT_KEY);
    settle(&mut rt);
    let compacted = asked(&mut replies).into_iter().any(|ask| {
        matches!(
            ask,
            Ask::Model(ClientTransition::CompactSession { session, request })
                if session == reference && request.instructions.is_none()
        )
    });
    assert!(
        compacted,
        "Compact context button dispatches CompactSession"
    );

    // Subagent sessions omit the Compact context button.
    let mut sub_snap = rt.state.model.open().snapshot().expect("snapshot").clone();
    sub_snap.session.parent = Some(shaman_protocol::SessionId::new());
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(sub_snap))),
    );
    settle(&mut rt);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "120K / 200K");
    assert!(
        find(&rt, ASIDE_CONTEXT_COMPACT_KEY).is_none(),
        "subagent sessions omit Compact context"
    );
}

#[test]
fn recorded_breakdown_shows_caption_beside_rows_in_aside_details() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 40_000,
            capacity_tokens: Some(200_000),
        });
    });
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    let req = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 40_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![ContextPart {
                    source: ContextSource::Messages,
                    tokens: 40_000,
                    items: Vec::new(),
                }],
                reserved_tokens: None,
                recorded: true,
            }),
        },
    );
    settle(&mut rt);

    assert_eq!(
        text_of(&rt, ASIDE_CONTEXT_RECORDED_KEY),
        "Last measured · provider not running"
    );
    assert!(find(&rt, &part_row_key(0)).is_some());
    assert!(find(&rt, ASIDE_CONTEXT_ERROR_KEY).is_none());
}

#[test]
fn unavailable_breakdown_shows_muted_reason_without_retry_button() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 40_000,
            capacity_tokens: Some(200_000),
        });
    });
    let _ = asked(&mut replies);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    let req = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req,
            result: Err(ContextBreakdownRefusal::Unavailable(
                "This session's provider is not running and no breakdown was recorded yet"
                    .to_owned(),
            )),
        },
    );
    settle(&mut rt);

    assert_eq!(
        text_of(&rt, ASIDE_CONTEXT_UNAVAILABLE_KEY),
        "This session's provider is not running and no breakdown was recorded yet"
    );
    assert!(find(&rt, ASIDE_CONTEXT_ERROR_KEY).is_none());
    assert!(
        find(&rt, ASIDE_CONTEXT_RETRY_KEY).is_none(),
        "unavailable breakdown omits useless Try again button"
    );

    // Starting a new turn refreshes an unavailable breakdown even before context_fill moves.
    let mut updated = rt.state.model.open().snapshot().expect("snapshot").clone();
    updated.turns.push(shaman_protocol::Turn {
        id: shaman_protocol::TurnId::new(),
        prompt_id: None,
        compaction_requested: None,
        agent: None,
        status: shaman_protocol::TurnStatus::Active,
        started_at: None,
        last_output_at: None,
        settled_at: None,
        usage: None,
        cost: None,
        cost_basis: None,
        cost_details: None,
        model_shares: Vec::new(),
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(updated))),
    );
    settle(&mut rt);
    assert_eq!(
        context_breakdown_requests(&mut replies).len(),
        1,
        "a new turn refreshes an unavailable breakdown automatically"
    );
}

fn selection(provider: &str, model: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new(model),
        options: Vec::new(),
    }
}

#[test]
fn breakdown_capable_provider_loads_and_keeps_segmented_bar_while_collapsed() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.agent_selection = Some(selection("claude", "claude-sonnet-4-6"));
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
    });

    // Collapsed Aside eagerly asks ReadContextBreakdown for providers that offer it.
    assert!(find(&rt, ASIDE_CONTEXT_DETAILS_KEY).is_none());
    let first_requests = context_breakdown_requests(&mut replies);
    assert_eq!(
        first_requests.len(),
        1,
        "collapsed Aside fetches breakdown automatically for breakdown-capable providers"
    );

    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: first_requests[0],
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 54_200,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 4_200,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Messages,
                        tokens: 50_000,
                        items: Vec::new(),
                    },
                ],
                reserved_tokens: Some(33_000),
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    assert!(
        find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some(),
        "collapsed bar renders segmented composition during normal usage"
    );
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SOLID_KEY).is_none());

    // Subsequent context_fill update refreshes in the background without reverting to a solid bar.
    let mut updated = rt.state.model.open().snapshot().expect("snapshot").clone();
    updated.session.context_fill = Some(ContextFill {
        occupied_tokens: 80_000,
        capacity_tokens: Some(200_000),
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(updated))),
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "40%");
    assert!(
        find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some(),
        "collapsed bar stays segmented while refreshing after a context_fill update"
    );
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SOLID_KEY).is_none());
    let refresh_requests = context_breakdown_requests(&mut replies);
    assert_eq!(
        refresh_requests.len(),
        1,
        "collapsed Aside refreshes breakdown automatically on context_fill update"
    );

    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: refresh_requests[0],
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 80_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 4_200,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Messages,
                        tokens: 75_800,
                        items: Vec::new(),
                    },
                ],
                reserved_tokens: Some(33_000),
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    // Opening Details reuses the already-fresh breakdown with no extra fetch.
    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "80K / 200K");
    assert!(find(&rt, &part_row_key(0)).is_some());
    assert!(find(&rt, &part_row_key(1)).is_some());
    assert!(
        context_breakdown_requests(&mut replies).is_empty(),
        "opening Details reuses the freshly fetched breakdown"
    );
}

#[test]
fn open_details_keeps_segmented_bar_rows_and_expanded_source_while_refreshing_and_coalesces_updates()
 {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.agent_selection = Some(selection("copilot", "gpt-5.4"));
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 50_000,
            capacity_tokens: Some(200_000),
        });
    });

    let initial_req = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: initial_req,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 50_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 3_400,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Instructions,
                        tokens: 14_800,
                        items: vec![
                            ContextItem {
                                label: "AGENTS.md".to_owned(),
                                tokens: 4_800,
                            },
                            ContextItem {
                                label: "CONTEXT.md".to_owned(),
                                tokens: 3_600,
                            },
                        ],
                    },
                    ContextPart {
                        source: ContextSource::Messages,
                        tokens: 31_800,
                        items: Vec::new(),
                    },
                ],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    // Open Details and expand Instructions (index 1).
    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    press(&mut rt, &part_row_key(1));
    settle(&mut rt);
    assert!(text_of(&rt, &item_row_key(1, 0)).contains("AGENTS.md"));
    assert!(context_breakdown_requests(&mut replies).is_empty());

    // First live update while Details is open.
    let mut updated_80k = rt.state.model.open().snapshot().expect("snapshot").clone();
    updated_80k.session.context_fill = Some(ContextFill {
        occupied_tokens: 80_000,
        capacity_tokens: Some(200_000),
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(updated_80k))),
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "40%");
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "80K / 200K");
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some());
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SOLID_KEY).is_none());
    assert!(find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_none());
    assert!(text_of(&rt, &item_row_key(1, 0)).contains("AGENTS.md"));
    let req_1 = {
        let reqs = context_breakdown_requests(&mut replies);
        assert_eq!(reqs.len(), 1);
        reqs[0]
    };

    // Second live update arrives before req_1 finishes: coalesced (no concurrent duplicate request).
    let mut updated_100k = rt.state.model.open().snapshot().expect("snapshot").clone();
    updated_100k.session.context_fill = Some(ContextFill {
        occupied_tokens: 100_000,
        capacity_tokens: Some(200_000),
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(updated_100k))),
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "50%");
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "100K / 200K");
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some());
    assert!(find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_none());
    assert!(
        context_breakdown_requests(&mut replies).is_empty(),
        "coalesces updates while a breakdown request is already in flight"
    );

    // req_1 lands with a new MCP tools category ahead of Instructions (shifting Instructions to index 2).
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req_1,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 80_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 3_400,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::McpTools,
                        tokens: 5_000,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Instructions,
                        tokens: 14_800,
                        items: vec![
                            ContextItem {
                                label: "AGENTS.md".to_owned(),
                                tokens: 4_800,
                            },
                            ContextItem {
                                label: "CONTEXT.md".to_owned(),
                                tokens: 3_600,
                            },
                        ],
                    },
                    ContextPart {
                        source: ContextSource::Messages,
                        tokens: 56_800,
                        items: Vec::new(),
                    },
                ],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    // Instructions stays expanded at its new index 2, and one follow-up fetch runs for 100K.
    assert!(text_of(&rt, &item_row_key(2, 0)).contains("AGENTS.md"));
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some());
    assert!(find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_none());
    let req_2 = {
        let reqs = context_breakdown_requests(&mut replies);
        assert_eq!(
            reqs.len(),
            1,
            "dispatches one follow-up fetch when context_fill moved while req_1 was in flight"
        );
        reqs[0]
    };

    // Follow-up lands and settles with no more requests.
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req_2,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 100_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 3_400,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::McpTools,
                        tokens: 5_000,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Instructions,
                        tokens: 14_800,
                        items: vec![ContextItem {
                            label: "AGENTS.md".to_owned(),
                            tokens: 4_800,
                        }],
                    },
                    ContextPart {
                        source: ContextSource::Messages,
                        tokens: 76_800,
                        items: Vec::new(),
                    },
                ],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "100K / 200K");
    assert!(text_of(&rt, &item_row_key(2, 0)).contains("AGENTS.md"));
    assert!(context_breakdown_requests(&mut replies).is_empty());
}

#[test]
fn provider_without_breakdown_capability_stays_solid_and_does_not_fetch_or_flash_spinner() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.agent_selection = Some(selection("codex", "gpt-5.4"));
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 42_500,
            capacity_tokens: Some(128_000),
        });
    });

    assert!(find(&rt, ASIDE_CONTEXT_BAR_SOLID_KEY).is_some());
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_none());
    assert!(
        context_breakdown_requests(&mut replies).is_empty(),
        "providers without breakdown capability do not ask ReadContextBreakdown when collapsed"
    );

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_TOTAL_KEY), "42.5K / 128K");
    assert!(find(&rt, ASIDE_CONTEXT_COMPACT_KEY).is_some());
    assert!(
        find(&rt, ASIDE_CONTEXT_LOADING_KEY).is_none(),
        "providers known not to offer breakdown never flash a loading spinner"
    );
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SOLID_KEY).is_some());
    assert!(context_breakdown_requests(&mut replies).is_empty());
}

#[test]
fn shut_aside_defers_eager_breakdown_fetch_until_aside_reopens() {
    let now = Rc::new(Cell::new(NOW));
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    land(&mut rt, settings(shaman_protocol::AppearanceMode::System));
    let _ = asked(&mut replies);
    rt.update(|w, _| {
        w.session_clock = SessionClock::at(now);
        w.panes.aside.set_open(false);
    });
    let session = fixtures::session();
    let reference = SessionReference::new(Outlook::Local, session.id);
    let mut snapshot = fixtures::snapshot(&session, "Shut aside test");
    snapshot.session.agent_selection = Some(selection("claude", "claude-sonnet-4-6"));
    snapshot.session.context_fill = Some(ContextFill {
        occupied_tokens: 54_200,
        capacity_tokens: Some(200_000),
    });
    rt.update({
        let reference = reference.clone();
        move |window, _| window.open_session(reference)
    });
    rt.frame(0.0);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference,
            snapshot: Box::new(snapshot),
        },
    );
    settle(&mut rt);

    assert!(find(&rt, BAND_CONTEXT_PILL_KEY).is_some());
    assert!(
        context_breakdown_requests(&mut replies).is_empty(),
        "shut Aside does not eagerly ask ReadContextBreakdown while hidden"
    );

    // Reopening the Aside triggers the eager fetch immediately.
    press(&mut rt, BAND_CONTEXT_PILL_KEY);
    settle(&mut rt);
    assert_eq!(
        context_breakdown_requests(&mut replies).len(),
        1,
        "reopening the Aside fetches the breakdown for a breakdown-capable provider"
    );
}

#[test]
fn clearing_context_fill_drops_stale_breakdown_from_previous_model() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.agent_selection = Some(selection("claude", "claude-sonnet-4-6"));
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_usd(1.42).unwrap(),
            is_partial: false,
        });
    });

    let req = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 54_200,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![ContextPart {
                    source: ContextSource::Messages,
                    tokens: 54_200,
                    items: Vec::new(),
                }],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    settle(&mut rt);
    assert!(find(&rt, &part_row_key(0)).is_some());

    // Start a refresh, then clear context_fill (model switch) before that refresh lands.
    let mut bumped = rt.state.model.open().snapshot().expect("snapshot").clone();
    bumped.session.context_fill = Some(ContextFill {
        occupied_tokens: 60_000,
        capacity_tokens: Some(200_000),
    });
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(bumped))),
    );
    settle(&mut rt);
    let in_flight_req = context_breakdown_requests(&mut replies)[0];

    let mut cleared = rt.state.model.open().snapshot().expect("snapshot").clone();
    cleared.session.context_fill = None;
    hand(
        &mut rt,
        RuntimeEvent::Session(SessionEvent::Snapshot(Box::new(cleared))),
    );
    settle(&mut rt);

    assert!(
        find(&rt, &part_row_key(0)).is_none(),
        "clearing context_fill drops breakdown rows from the previous model"
    );

    // A late reply from the pre-clear request must not resurrect the old model's breakdown.
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: in_flight_req,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 60_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![ContextPart {
                    source: ContextSource::Messages,
                    tokens: 60_000,
                    items: Vec::new(),
                }],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    assert!(
        find(&rt, &part_row_key(0)).is_none(),
        "late pre-clear breakdown reply is ignored after context_fill clears"
    );
}

fn switch_to(rt: &mut Runtime<Window>, reference: &SessionReference) {
    let reference = reference.clone();
    rt.update(move |window, _| window.open_session(reference));
    rt.frame(0.0);
}

#[test]
fn switching_to_unvisited_session_holds_previous_context_and_position_while_loading() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, _) = open_session(now, |snap| {
        snap.session.agent_selection = Some(selection("claude", "claude-sonnet-4-6"));
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
        snap.own_cost = Some(CostTotal {
            cost: Cost::from_usd(0.48).unwrap(),
            is_partial: false,
        });
    });

    let first_req = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: first_req,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 54_200,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![ContextPart {
                    source: ContextSource::Messages,
                    tokens: 54_200,
                    items: Vec::new(),
                }],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    let subagents_y_before = element(&rt, "aside-subagents").rect[1];
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some());

    // Switch to an unvisited session without delivering its snapshot yet.
    let next_session = fixtures::session();
    let next_ref = SessionReference::new(Outlook::Local, next_session.id);
    switch_to(&mut rt, &next_ref);
    rt.frame(1.0 / 60.0);

    assert!(
        find(&rt, ASIDE_CONTEXT_KEY).is_some(),
        "context section stays mounted while the next session's snapshot is in flight"
    );
    assert_eq!(
        text_of(&rt, ASIDE_CONTEXT_FILL_KEY),
        "27%",
        "previous fill stays visible while loading an unvisited session"
    );
    assert!(
        find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some(),
        "previous segmented bar stays visible while loading an unvisited session"
    );
    let subagents_y_loading = element(&rt, "aside-subagents").rect[1];
    assert!(
        (subagents_y_loading - subagents_y_before).abs() < 1.0,
        "subagents section must not jump while switching sessions (before={subagents_y_before}, loading={subagents_y_loading})"
    );

    // Pressing Details while the next session is still loading must not arm expansion for it.
    press(&mut rt, ASIDE_CONTEXT_TOGGLE_KEY);
    rt.frame(0.0);
    assert!(find(&rt, ASIDE_CONTEXT_DETAILS_KEY).is_none());

    // Once the new session hydrates, Context updates in place and Details stays collapsed.
    let mut next_snap = fixtures::snapshot(&next_session, "Second session");
    next_snap.session.agent_selection = Some(selection("codex", "gpt-5.4"));
    next_snap.session.context_fill = Some(ContextFill {
        occupied_tokens: 120_000,
        capacity_tokens: Some(200_000),
    });
    next_snap.total_cost = Some(CostTotal {
        cost: Cost::from_usd(0.12).unwrap(),
        is_partial: false,
    });
    next_snap.own_cost = next_snap.total_cost;
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: next_ref,
            snapshot: Box::new(next_snap),
        },
    );
    settle(&mut rt);

    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "60%");
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_COST_KEY), "Cost\n$0.12");
    assert!(
        find(&rt, ASIDE_CONTEXT_DETAILS_KEY).is_none(),
        "pressing Details while loading does not pop Details open once hydrated"
    );

    // Switching to a session that hydrates with empty telemetry hides Context once it lands.
    let empty_session = fixtures::session();
    let empty_ref = SessionReference::new(Outlook::Local, empty_session.id);
    switch_to(&mut rt, &empty_ref);
    assert!(find(&rt, ASIDE_CONTEXT_KEY).is_some());

    let empty_snap = fixtures::snapshot(&empty_session, "Empty session");
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: empty_ref,
            snapshot: Box::new(empty_snap),
        },
    );
    settle(&mut rt);
    assert!(
        find(&rt, ASIDE_CONTEXT_KEY).is_none(),
        "context hides once an open session hydrates with no telemetry"
    );
}

#[test]
fn switching_back_to_visited_session_restores_cached_telemetry_and_breakdown_immediately() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, mut replies, ref_a) = open_session(now, |snap| {
        snap.session.agent_selection = Some(selection("claude", "claude-sonnet-4-6"));
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
        snap.total_cost = Some(CostTotal {
            cost: Cost::from_usd(0.48).unwrap(),
            is_partial: false,
        });
        snap.own_cost = snap.total_cost;
    });
    let snap_a = rt
        .state
        .model
        .open()
        .snapshot()
        .expect("snapshot A")
        .clone();

    let req_a = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req_a,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 54_200,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![
                    ContextPart {
                        source: ContextSource::SystemPrompt,
                        tokens: 4_200,
                        items: Vec::new(),
                    },
                    ContextPart {
                        source: ContextSource::Messages,
                        tokens: 50_000,
                        items: Vec::new(),
                    },
                ],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);

    // Visit session B and load its breakdown.
    let session_b = fixtures::session();
    let ref_b = SessionReference::new(Outlook::Local, session_b.id);
    switch_to(&mut rt, &ref_b);
    let mut snap_b = fixtures::snapshot(&session_b, "Subagent B");
    snap_b.session.agent_selection = Some(selection("claude", "claude-sonnet-4-6"));
    snap_b.session.context_fill = Some(ContextFill {
        occupied_tokens: 120_000,
        capacity_tokens: Some(200_000),
    });
    snap_b.total_cost = Some(CostTotal {
        cost: Cost::from_usd(0.12).unwrap(),
        is_partial: false,
    });
    snap_b.own_cost = snap_b.total_cost;
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_b,
            snapshot: Box::new(snap_b),
        },
    );
    settle(&mut rt);
    let req_b = context_breakdown_requests(&mut replies)[0];
    hand(
        &mut rt,
        RuntimeEvent::ContextBreakdownRead {
            request_id: req_b,
            result: Ok(ContextBreakdown {
                fill: ContextFill {
                    occupied_tokens: 120_000,
                    capacity_tokens: Some(200_000),
                },
                parts: vec![ContextPart {
                    source: ContextSource::Messages,
                    tokens: 120_000,
                    items: Vec::new(),
                }],
                reserved_tokens: None,
                recorded: false,
            }),
        },
    );
    settle(&mut rt);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "60%");
    let subagents_y_before = element(&rt, "aside-subagents").rect[1];

    // Switch back to A — before SessionAttached(A) arrives, A's cached telemetry & segmented bar appear immediately.
    switch_to(&mut rt, &ref_a);

    assert!(find(&rt, ASIDE_CONTEXT_KEY).is_some());
    assert_eq!(
        text_of(&rt, ASIDE_CONTEXT_FILL_KEY),
        "27%",
        "switching back to a visited session shows its cached fill on frame 0"
    );
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_COST_KEY), "Cost\n$0.48");
    assert!(
        find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some(),
        "switching back to a visited session restores its cached segmented bar on frame 0"
    );
    let subagents_y_after = element(&rt, "aside-subagents").rect[1];
    assert!(
        (subagents_y_after - subagents_y_before).abs() < 1.0,
        "subagents section does not shift when switching back to a visited session"
    );

    // When SessionAttached(A) arrives with the same stamp, no redundant breakdown read is requested.
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_a.clone(),
            snapshot: Box::new(snap_a.clone()),
        },
    );
    settle(&mut rt);
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some());
    assert!(
        context_breakdown_requests(&mut replies).is_empty(),
        "fresh cached breakdown is reused without re-fetching"
    );

    // If A's fill moved while we were away, returning to A keeps the cached segmented bar while refreshing once.
    let mut moved_a = snap_a;
    moved_a.session.context_fill = Some(ContextFill {
        occupied_tokens: 100_000,
        capacity_tokens: Some(200_000),
    });
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_a,
            snapshot: Box::new(moved_a),
        },
    );
    settle(&mut rt);
    assert_eq!(text_of(&rt, ASIDE_CONTEXT_FILL_KEY), "50%");
    assert!(find(&rt, ASIDE_CONTEXT_BAR_SEGMENTED_KEY).is_some());
    assert_eq!(
        context_breakdown_requests(&mut replies).len(),
        1,
        "stale cached breakdown triggers one background refresh"
    );
}

#[test]
fn landing_and_attach_error_clear_held_context_while_band_pill_and_dividers_stay_keyed() {
    let now = Rc::new(Cell::new(NOW));
    let (mut rt, _, _) = open_session(now, |snap| {
        snap.session.context_fill = Some(ContextFill {
            occupied_tokens: 54_200,
            capacity_tokens: Some(200_000),
        });
    });

    assert!(find(&rt, "aside-context-divider").is_some());
    assert!(find(&rt, "aside-subagents-divider").is_some());
    assert!(find(&rt, "aside-context-bar-solid-fill").is_some());

    // With the Aside shut, switching to another session keeps the Band pill mounted while loading.
    rt.update(|w, _| w.panes.aside.set_open(false));
    settle(&mut rt);
    assert!(find(&rt, BAND_CONTEXT_PILL_KEY).is_some());

    let next_session = fixtures::session();
    let next_ref = SessionReference::new(Outlook::Local, next_session.id);
    switch_to(&mut rt, &next_ref);
    assert!(
        find(&rt, BAND_CONTEXT_PILL_KEY).is_some(),
        "band fallback pill stays mounted while the next session is loading"
    );

    // An attach failure clears held context so stale telemetry is not shown over an error.
    hand(
        &mut rt,
        RuntimeEvent::SessionAttachFailed {
            reference: next_ref,
            failure: shaman_client_model::session::AttachFailure::other("session not found"),
        },
    );
    settle(&mut rt);
    assert!(find(&rt, BAND_CONTEXT_PILL_KEY).is_none());

    // Reopen Aside, hydrate a session with telemetry, then fail attaching to an unreachable Remote:
    // waiting_for_remote clears held context immediately rather than keeping stale numbers on screen.
    rt.update(|w, _| w.panes.aside.set_open(true));
    let third = fixtures::session();
    let third_ref = SessionReference::new(Outlook::Local, third.id);
    let mut third_snap = fixtures::snapshot(&third, "Third");
    third_snap.session.context_fill = Some(ContextFill {
        occupied_tokens: 40_000,
        capacity_tokens: Some(200_000),
    });
    switch_to(&mut rt, &third_ref);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: third_ref.clone(),
            snapshot: Box::new(third_snap.clone()),
        },
    );
    settle(&mut rt);
    assert!(find(&rt, ASIDE_CONTEXT_KEY).is_some());

    let remote_session = fixtures::session();
    let remote_ref = SessionReference::new(Outlook::Remote("studio".to_owned()), remote_session.id);
    switch_to(&mut rt, &remote_ref);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttachFailed {
            reference: remote_ref,
            failure: shaman_client_model::session::AttachFailure::remote_unreachable(
                "studio did not answer",
            ),
        },
    );
    settle(&mut rt);
    assert!(
        find(&rt, ASIDE_CONTEXT_KEY).is_none(),
        "waiting for an unreachable remote clears held context"
    );

    // Reopen a hydrated session and leave to Landing: context hides at once.
    switch_to(&mut rt, &third_ref);
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: third_ref,
            snapshot: Box::new(third_snap),
        },
    );
    settle(&mut rt);
    assert!(find(&rt, ASIDE_CONTEXT_KEY).is_some());

    rt.update(|w, _| w.leave_session());
    rt.frame(0.0);
    assert!(
        find(&rt, ASIDE_CONTEXT_KEY).is_none(),
        "leaving to Landing clears held context immediately"
    );
}
