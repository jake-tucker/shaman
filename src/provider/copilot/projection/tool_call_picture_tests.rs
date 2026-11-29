//! What Copilot sends for a picture a Tool Call returned, run through the adapter (ADR-0088): the
//! probe of jake-tucker/shaman#807's captures, each a live CLI's events for one Turn cut down to
//! the tool and model events, with their pictures restored as [`crate::pictures::captures`] says.
//!
//! Sixteen of the probe's twenty-four Copilot captures run here. Each of the other eight holds
//! nothing one run here does not:
//!
//! - `mcp-1mib` and `mcp-6mib`: an MCP picture kept as the tool's own bytes beside the Model's
//!   copy, as `mcp-3mib`'s is.
//! - `mcp-under-10mib`: MCP pictures of 7.5 to 10.2 MB kept whole, as `mcp-edge-10mib`'s are.
//! - `view-6mib`: `view` of a large file, the Model's shrunk copy, as `view-3mib`'s.
//! - `view-edge-3mib`: `view` of a file just under 3 MiB, its own bytes, as `view-common`'s and
//!   the 1 MiB one of `view-1mib-and-4000px` are.
//! - `resume-cold`, `resume-warm` and `cli-1.0.116-resume-cold`: what streamed before each resume
//!   is the shapes of `mcp-common` and `view-common`; the resume streamed no tool event; and the
//!   rest is history read with `session.getMessages`, which Shaman never asks.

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

/// The seam this runs at is the one every event Copilot sends reaches: what the SDK delivers and
/// what the event drain hands back after the SDK dropped it go through the same forwarding, which
/// reads an event for its context report and queues it for [`project_session_event`]. The drain
/// itself only holds an event's identity and the event, reading nothing of what it carries.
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

#[test]
fn another_model_sees_the_same_shapes_kept_the_same_way() {
    let events = capture("copilot/luna-mixed");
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
            (
                "picture".to_owned(),
                vec![("image/png".to_owned(), 8290)],
                1
            ),
            (
                "two_pictures".to_owned(),
                vec![
                    ("image/png".to_owned(), 8290),
                    ("image/jpeg".to_owned(), 1699)
                ],
                2
            ),
        ]
    );
}

#[test]
fn views_webp_is_kept_and_an_mcp_webp_never_arrives() {
    let events = capture("copilot/webp-64px");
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
            ("view".to_owned(), vec![("image/webp".to_owned(), 1572)], 1),
            ("picture".to_owned(), vec![], 0),
        ]
    );
}

#[test]
fn a_picture_whose_claimed_type_is_not_its_own_is_told_by_its_first_bytes() {
    // Copilot drops every MCP picture whose bytes are not what it was called, so none of the
    // probe's mislabelled pictures arrives.
    let events = capture("copilot/mcp-mislabelled");
    let calls = tool_calls(&events);
    assert_eq!(calls.len(), 5);
    for settled in &calls {
        assert!(settled.pictures.is_empty(), "{settled:?}");
        assert_eq!(settled.omitted_parts, 0);
    }
    // A picture that did arrive, its claimed type made another's: what it is comes of its bytes.
    let mut events = capture("copilot/mcp-common");
    for event in &mut events {
        if event["type"] == "tool.execution_complete" {
            for part in event["data"]["result"]["contents"]
                .as_array_mut()
                .into_iter()
                .flatten()
            {
                part["mimeType"] = Value::String("image/gif".to_owned());
            }
        }
    }
    assert_eq!(
        tool_calls(&events)[0].lengths(),
        [("image/png".to_owned(), 8290)]
    );
}

#[test]
fn a_picture_past_ten_mebibytes_never_arrives_and_holds_no_entry() {
    for name in ["copilot/mcp-over-10mib", "copilot/mcp-20mib"] {
        let events = capture(name);
        let [dropped] = &tool_calls(&events)[..] else {
            panic!("{name}: one Tool Call");
        };
        assert!(
            dropped.pictures.is_empty(),
            "{name}: Copilot dropped the part"
        );
        assert_eq!(dropped.omitted_parts, 0, "{name}");
        assert_eq!(dropped.status, ProviderToolCallStatus::Completed, "{name}");
    }
    for name in ["copilot/view-edge-10mib", "copilot/view-20mib"] {
        let events = capture(name);
        let refused = tool_calls(&events)
            .into_iter()
            .filter(|settled| settled.status == ProviderToolCallStatus::Failed)
            .collect::<Vec<_>>();
        let [refused] = &refused[..] else {
            panic!("{name}: `view` refuses one file past 10 MiB");
        };
        assert!(refused.pictures.is_empty(), "{name}");
        assert_eq!(refused.omitted_parts, 0, "{name}");
    }
    let events = capture("copilot/view-edge-10mib");
    let kept = tool_calls(&events)
        .into_iter()
        .filter(|settled| settled.status == ProviderToolCallStatus::Completed)
        .map(|settled| settled.lengths())
        .collect::<Vec<_>>();
    assert_eq!(
        kept,
        [vec![("image/png".to_owned(), 3_140_913)]],
        "a file of exactly 10 MiB, its Model's copy"
    );
}

#[test]
fn views_picture_of_many_pixels_is_the_models_smaller_copy() {
    let events = capture("copilot/view-1mib-and-4000px");
    let kept = tool_calls(&events)
        .into_iter()
        .filter(|settled| !settled.pictures.is_empty())
        .map(|settled| {
            (
                settled.name.clone(),
                settled.lengths(),
                settled.omitted_parts,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        kept,
        [
            (
                "view".to_owned(),
                vec![("image/png".to_owned(), 1_048_817)],
                1
            ),
            // The 4000 px square of 56,332 bytes, as the 2000 px copy the Model was sent.
            ("view".to_owned(), vec![("image/png".to_owned(), 63_638)], 1),
        ]
    );
}

#[test]
fn views_picture_left_out_or_sent_elsewhere_could_not_be_read() {
    // No capture holds one: `view-common`'s first result, its picture as the SDK says Copilot may
    // send it, left out for its size, or as a reference to bytes sent once in an event of their
    // own.
    for standing in [
        serde_json::json!({
            "type": "image", "mimeType": "image/png", "byteLength": 8290,
            "omittedReason": "too_large",
        }),
        serde_json::json!({
            "type": "image", "mimeType": "image/png", "byteLength": 8290,
            "assetId": "sha256:eebf856e016f41071cf75022c381da134f0749e5a8cf753eeedfcb3888f2946c",
        }),
    ] {
        let mut events = capture("copilot/view-common");
        let first = events
            .iter_mut()
            .find(|event| {
                event["type"] == "tool.execution_complete"
                    && event["data"]["result"]["binaryResultsForLlm"].is_array()
            })
            .expect("a view's completion");
        first["data"]["result"]["binaryResultsForLlm"] = serde_json::json!([standing]);
        let first = &tool_calls(&events)[0];
        assert_eq!(
            first.pictures.as_read(),
            [Err(crate::protocol::PictureNotKept::Unreadable)],
            "{standing}"
        );
        assert_eq!(first.omitted_parts, 1);
    }
}
