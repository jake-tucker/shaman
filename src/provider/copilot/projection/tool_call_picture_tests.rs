//! What Copilot sends for a picture a Tool Call returned, run through the adapter (ADR-0088): the
//! probe of jake-tucker/shaman#807's captures, each a live CLI's events for one Turn cut down to
//! the tool and model events, with their pictures restored as [`crate::pictures::captures`] says.

use copilot_sdk::SessionEvent;
use serde_json::Value;

use super::{CopilotCorrelation, project_session_event};
use crate::pictures::captures::{capture, id_of};
use crate::protocol::AttachmentId;
use crate::provider::{ProviderEvent, ProviderToolCallStatus, ToolCallPictures};

/// A settled Tool Call, as the adapter reports it.
#[derive(Debug)]
struct Settled {
    name: String,
    status: ProviderToolCallStatus,
    omitted_parts: u32,
    pictures: ToolCallPictures,
}

impl Settled {
    /// The id, kind and length of each picture it returned, in its order.
    fn kept(&self) -> Vec<(AttachmentId, String, u64)> {
        self.pictures
            .as_read()
            .into_iter()
            .map(|read| {
                let read: crate::protocol::AttachmentDescriptor =
                    read.expect("every picture of the capture is one");
                (read.id, read.mime_type, read.byte_length)
            })
            .collect()
    }

    fn lengths(&self) -> Vec<(String, u64)> {
        self.kept()
            .into_iter()
            .map(|(_, kind, length)| (kind, length))
            .collect()
    }
}

fn session_event(event: &Value) -> SessionEvent {
    serde_json::from_value(event.clone()).expect("a captured event is a Session event")
}

/// Everything the events project, within a Turn of the owning Session.
fn project(events: &[Value]) -> Vec<ProviderEvent> {
    let mut correlation = CopilotCorrelation::new();
    correlation.begin_turn().expect("open the Turn");
    events
        .iter()
        .flat_map(|event| {
            project_session_event(&mut correlation, session_event(event))
                .unwrap_or_else(|error| panic!("{} projects cleanly: {error}", event["type"]))
        })
        .map(|attributed| attributed.event)
        .collect()
}

/// Every Tool Call the events settle, in the order they settle.
fn settled(events: &[Value]) -> Vec<Settled> {
    let mut names = std::collections::HashMap::new();
    let mut settled = Vec::new();
    for event in project(events) {
        match event {
            ProviderEvent::ToolCallStarted {
                activity_id, name, ..
            } => {
                names.insert(activity_id, name);
            }
            ProviderEvent::ToolCallCompleted {
                activity_id,
                status,
                omitted_parts,
                pictures,
            } => settled.push(Settled {
                name: names.remove(&activity_id).expect("a started Tool Call"),
                status,
                omitted_parts,
                pictures,
            }),
            _ => {}
        }
    }
    settled
}

/// The Tool Calls `events` settle that are not the tool search loading a deferred MCP tool.
fn tool_calls(events: &[Value]) -> Vec<Settled> {
    settled(events)
        .into_iter()
        .filter(|settled| settled.name != "tool_search_tool")
        .collect()
}

#[test]
fn an_mcp_tools_picture_is_its_own_bytes_and_not_the_models_copy() {
    let name = "copilot/mcp-common";
    let events = capture(name);
    let said = tool_calls(&events)
        .iter()
        .map(|settled| (settled.lengths(), settled.omitted_parts))
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            (vec![("image/png".to_owned(), 8290)], 1),
            (vec![("image/jpeg".to_owned(), 1699)], 1),
            // The Model's copy of the GIF is a 601-byte PNG.
            (vec![("image/gif".to_owned(), 3143)], 1),
            // Copilot drops an MCP WebP: its `contents` is empty, and nothing was left out.
            (vec![], 0),
        ]
    );
    assert_eq!(tool_calls(&events)[0].kept()[0].0, id_of(name, "eebf856e"));

    let name = "copilot/mcp-3mib";
    let events = capture(name);
    let [big] = &tool_calls(&events)[..] else {
        panic!("one Tool Call");
    };
    assert_eq!(
        big.kept(),
        [(id_of(name, "de4011d9"), "image/png".to_owned(), 3_147_775)],
        "the tool's 3 MiB PNG, not the 3,140,913 bytes it was shrunk to for the Model"
    );
}

#[test]
fn an_mcp_tools_pictures_stand_in_order_its_embedded_resource_is_one_and_its_link_is_not() {
    let name = "copilot/mcp-mixed";
    let events = capture(name);
    let calls = tool_calls(&events);
    let said = calls
        .iter()
        .map(|settled| {
            (
                settled.name.clone(),
                settled.lengths(),
                settled.omitted_parts,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            (
                "two_pictures".to_owned(),
                vec![
                    ("image/png".to_owned(), 8290),
                    ("image/jpeg".to_owned(), 1699)
                ],
                2
            ),
            (
                "resource_picture".to_owned(),
                vec![("image/png".to_owned(), 8290)],
                1
            ),
            ("linked_picture".to_owned(), vec![], 1),
        ],
        "a resource link hands over no bytes and is still a part not shown"
    );
    assert_eq!(calls[1].kept()[0].0, id_of(name, "eebf856e"));
}

#[test]
fn views_picture_is_the_models_copy_and_counts_one_part_not_shown() {
    let events = capture("copilot/view-common");
    let said = tool_calls(&events)
        .iter()
        .map(|settled| {
            (
                settled.name.clone(),
                settled.lengths(),
                settled.omitted_parts,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            ("view".to_owned(), vec![("image/png".to_owned(), 8290)], 1),
            ("view".to_owned(), vec![("image/jpeg".to_owned(), 1699)], 1),
            // `view` hands the Model a GIF as a PNG it made, and that is all it sends.
            ("view".to_owned(), vec![("image/png".to_owned(), 601)], 1),
            ("view".to_owned(), vec![("image/webp".to_owned(), 34)], 1),
        ]
    );

    let name = "copilot/view-3mib";
    let events = capture(name);
    let [view] = &tool_calls(&events)[..] else {
        panic!("one view");
    };
    assert_eq!(
        view.kept(),
        [(id_of(name, "69bb6b61"), "image/png".to_owned(), 3_140_913)]
    );
}

#[test]
fn what_copilot_refuses_or_drops_holds_no_picture() {
    for name in ["copilot/view-other", "copilot/mcp-other"] {
        let events = capture(name);
        let calls = tool_calls(&events);
        assert!(!calls.is_empty(), "{name}");
        for settled in calls {
            assert!(settled.pictures.is_empty(), "{name}: {settled:?}");
            assert_eq!(settled.omitted_parts, 0, "{name}: {settled:?}");
        }
    }
}

#[test]
fn a_picture_of_ten_mebibytes_is_kept_whole() {
    let events = capture("copilot/mcp-edge-10mib");
    let said = tool_calls(&events)
        .iter()
        .map(|settled| (settled.lengths(), settled.omitted_parts))
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            (vec![("image/png".to_owned(), 10_480_000)], 1),
            (vec![("image/png".to_owned(), 10_485_760)], 1),
            // One byte more, and Copilot dropped the part.
            (vec![], 0),
        ]
    );
}

#[test]
fn a_failed_tool_calls_picture_is_kept() {
    // No failed call that returned a picture was captured; this is an MCP picture's completion
    // marked failed, as a tool reporting an error with a picture would be.
    let mut events = capture("copilot/mcp-common");
    for event in &mut events {
        if event["type"] == "tool.execution_complete" {
            event["data"]["success"] = Value::Bool(false);
        }
    }
    let first = &tool_calls(&events)[0];
    assert_eq!(first.status, ProviderToolCallStatus::Failed);
    assert_eq!(first.lengths(), [("image/png".to_owned(), 8290)]);
}

#[test]
fn the_three_model_events_that_repeat_a_picture_are_never_read() {
    for name in [
        "copilot/mcp-3mib",
        "copilot/view-3mib",
        "copilot/view-common",
    ] {
        let events = capture(name);
        let model_events = events
            .iter()
            .filter(|event| {
                event["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("model."))
            })
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            model_events
                .iter()
                .any(|event| event.to_string().contains("base64,")
                    || event["data"]["toolResult"]["binaryResultsForLlm"]
                        .as_array()
                        .is_some_and(|parts| !parts.is_empty())),
            "{name} repeats a picture in a model event"
        );
        assert_eq!(project(&model_events), [], "{name}");

        let without = events
            .iter()
            .filter(|event| !model_events.contains(event))
            .cloned()
            .collect::<Vec<_>>();
        let pictures = |events: &[Value]| {
            tool_calls(events)
                .into_iter()
                .map(|settled| settled.kept())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            pictures(&events),
            pictures(&without),
            "{name}: the Tool Calls' pictures are their completions' alone"
        );
    }
}
