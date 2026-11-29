//! What Claude's CLI sends for a picture a Tool Call returned, run through the adapter (ADR-0088):
//! the probe of jake-tucker/shaman#807's captures, each a live CLI's stream-json for one or more
//! Turns, with their pictures restored as [`crate::pictures::captures`] says.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::{ClaudeCacheLifetimes, ClaudeProjection, ClaudeResumeState, TurnInFlight};
use crate::pictures::captures::{capture, id_of};
use crate::protocol::{AttachmentDescriptor, AttachmentId, PictureNotKept};
use crate::provider::{
    AttributedProviderEvent, ProviderEvent, ProviderToolCallStatus, ToolCallPictures,
};

/// A settled Tool Call, as the adapter reports it.
#[derive(Debug)]
struct Settled {
    name: String,
    status: ProviderToolCallStatus,
    omitted_parts: u32,
    pictures: ToolCallPictures,
}

impl Settled {
    fn read(&self) -> Vec<Result<AttachmentDescriptor, PictureNotKept>> {
        self.pictures.as_read()
    }

    /// The id, kind and length of each picture it returned, in its order.
    fn kept(&self) -> Vec<(AttachmentId, String, u64)> {
        self.read()
            .into_iter()
            .map(|read| {
                let read = read.expect("every picture of the capture is one");
                (read.id, read.mime_type, read.byte_length)
            })
            .collect()
    }
}

fn project(events: &[Value]) -> Vec<AttributedProviderEvent> {
    let mut projection = ClaudeProjection::new(
        TurnInFlight::new(),
        ClaudeResumeState::default(),
        PathBuf::from("/work"),
        ClaudeCacheLifetimes::default(),
    );
    events
        .iter()
        .flat_map(|event| {
            projection
                .project(event.clone())
                .expect("the event projects")
        })
        .collect()
}

/// Every Tool Call the events settle, in the order they settle.
fn settled(events: &[Value]) -> Vec<Settled> {
    let projected = project(events);
    let mut names = std::collections::HashMap::new();
    let mut settled = Vec::new();
    for attributed in projected {
        match attributed.event {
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

/// The `user` events of a capture carrying a tool result.
fn tool_results(events: &mut [Value]) -> impl Iterator<Item = &mut Value> {
    events.iter_mut().filter(|event| {
        event["type"] == "user"
            && event["message"]["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"))
    })
}

#[test]
fn a_read_pictures_bytes_are_the_block_in_the_tool_result_and_the_copy_beside_it_is_not_read() {
    let mut events = capture("claude/read-png");
    let png = id_of("claude/read-png", "eebf856e");
    // The copy the CLI writes beside the result, made another picture, so a reading of it would
    // show.
    for result in tool_results(&mut events) {
        let beside = result["tool_use_result"]["file"]["base64"]
            .as_str()
            .expect("Read writes its copy beside the result");
        assert_eq!(
            beside,
            result["message"]["content"][0]["content"][0]["source"]["data"]
        );
        result["tool_use_result"]["file"]["base64"] = json!("R0lGODlhAQABAAAAACw=");
    }

    let [read] = &settled(&events)[..] else {
        panic!("the capture settles one Tool Call");
    };
    assert_eq!(read.name, "Read");
    assert_eq!(read.status, ProviderToolCallStatus::Completed);
    assert_eq!(read.kept(), [(png, "image/png".to_owned(), 8290)]);
    assert_eq!(
        read.omitted_parts, 1,
        "a Picture is still counted among the parts not shown"
    );
}

#[test]
fn reads_of_a_jpeg_a_gif_and_a_webp_each_return_the_files_own_bytes_told_by_their_first_bytes() {
    let events = capture("claude/read-jpeg-gif-webp");
    let said = settled(&events)
        .iter()
        .map(|settled| {
            let [(_, kind, length)] = &settled.kept()[..] else {
                panic!("each Read returns one picture: {settled:?}");
            };
            (kind.clone(), *length, settled.omitted_parts)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            ("image/jpeg".to_owned(), 1699, 1),
            ("image/gif".to_owned(), 3143, 1),
            ("image/webp".to_owned(), 34, 1),
        ]
    );
}

#[test]
fn an_mcp_tools_pictures_are_its_image_blocks_in_order_and_the_clis_own_text_between_is_output() {
    let events = capture("claude/mcp-picture-png-jpeg-gif-webp");
    let said = settled(&events)
        .iter()
        .map(|settled| {
            (
                settled.name.clone(),
                settled
                    .kept()
                    .into_iter()
                    .map(|(_, kind, length)| (kind, length))
                    .collect::<Vec<_>>(),
                settled.omitted_parts,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        said,
        [
            (
                "picture".to_owned(),
                vec![("image/png".to_owned(), 8290)],
                1
            ),
            (
                "picture".to_owned(),
                vec![("image/jpeg".to_owned(), 1699)],
                1
            ),
            (
                "picture".to_owned(),
                vec![("image/gif".to_owned(), 3143)],
                1
            ),
            ("picture".to_owned(), vec![("image/webp".to_owned(), 34)], 1),
        ],
        "the ToolSearch that loads the deferred tool first is plumbing and settles nothing"
    );

    let events = capture("claude/mcp-two-pictures");
    let [two] = &settled(&events)[..] else {
        panic!("one Tool Call");
    };
    assert_eq!(
        two.kept(),
        [
            (
                id_of("claude/mcp-two-pictures", "eebf856e"),
                "image/png".to_owned(),
                8290
            ),
            (
                id_of("claude/mcp-two-pictures", "b0abb1fd"),
                "image/jpeg".to_owned(),
                1699
            ),
        ]
    );
    assert_eq!(two.omitted_parts, 2);
}

#[test]
fn an_embedded_resource_arrives_as_a_picture_and_a_resource_link_as_text() {
    let events = capture("claude/mcp-resource-picture");
    let [resource] = &settled(&events)[..] else {
        panic!("one Tool Call");
    };
    assert_eq!(
        resource.kept(),
        [(
            id_of("claude/mcp-resource-picture", "eebf856e"),
            "image/png".to_owned(),
            8290
        )]
    );
    assert_eq!(resource.omitted_parts, 1);

    let events = capture("claude/mcp-linked-picture");
    let [link] = &settled(&events)[..] else {
        panic!("one Tool Call");
    };
    assert!(
        link.pictures.is_empty(),
        "a resource link hands over no bytes"
    );
    assert_eq!(link.omitted_parts, 0, "the CLI wrote the link as text");
}

#[test]
fn a_large_picture_is_the_jpeg_the_cli_made_of_it() {
    let events = capture("claude/mcp-big-picture-6");
    let [big] = &settled(&events)[..] else {
        panic!("one Tool Call");
    };
    assert_eq!(
        big.kept(),
        [(
            id_of("claude/mcp-big-picture-6", "f0b7b05a"),
            "image/jpeg".to_owned(),
            477_309
        )]
    );
}

#[test]
fn a_kind_no_picture_may_be_never_arrives_as_one() {
    for name in ["claude/read-tiff-bmp-heic-svg", "claude/mcp-picture-tiff"] {
        let events = capture(name);
        let settled = settled(&events);
        assert!(!settled.is_empty());
        for settled in settled {
            assert!(settled.pictures.is_empty(), "{name}: {settled:?}");
            assert_eq!(settled.omitted_parts, 0, "{name}: {settled:?}");
        }
    }
}

#[test]
fn a_pdfs_document_block_stays_counted_and_is_no_picture() {
    let events = capture("claude/read-pdf");
    let [pdf] = &settled(&events)[..] else {
        panic!("one Tool Call");
    };
    assert!(pdf.pictures.is_empty());
    assert_eq!(pdf.omitted_parts, 1);
}

#[test]
fn a_tool_reference_block_is_plumbing_and_stops_being_counted() {
    // The capture's one tool_reference is the result of a ToolSearch, which is plumbing and
    // settles no Tool Call; here a Tool Call's result carries one, as a result may.
    let mut events = capture("claude/mcp-two-pictures");
    for result in tool_results(&mut events) {
        let blocks = result["message"]["content"][0]["content"]
            .as_array_mut()
            .expect("a result of blocks");
        if blocks.iter().any(|block| block["type"] == "image") {
            blocks.push(json!({"type": "tool_reference", "tool_name": "mcp__pictures__picture"}));
        }
    }
    let [two] = &settled(&events)[..] else {
        panic!("one Tool Call");
    };
    assert_eq!(
        two.omitted_parts, 2,
        "the two pictures, and not the tool_reference"
    );
    assert_eq!(two.pictures.len(), 2);
}

#[test]
fn a_failed_tool_calls_picture_is_kept() {
    // No failed call that returned a picture was captured; this is the Read's result marked
    // failed, as a tool reporting an error with a picture would be.
    let mut events = capture("claude/read-png");
    for result in tool_results(&mut events) {
        result["message"]["content"][0]["is_error"] = json!(true);
    }
    let [failed] = &settled(&events)[..] else {
        panic!("one Tool Call");
    };
    assert_eq!(failed.status, ProviderToolCallStatus::Failed);
    assert_eq!(failed.kept().len(), 1);
}

#[test]
fn a_tool_call_that_never_completes_holds_no_picture() {
    // The capture up to the moment the Read's result would arrive, and then the Turn's result.
    let events = capture("claude/read-png");
    let result_at = events
        .iter()
        .position(|event| event["type"] == "user")
        .expect("the Read's result");
    let mut cut = events[..result_at].to_vec();
    cut.extend(
        events
            .iter()
            .filter(|event| event["type"] == "result")
            .cloned(),
    );
    let settled = settled(&cut);
    let [unanswered] = &settled[..] else {
        panic!("the Turn's end settles the Read: {settled:?}");
    };
    assert_ne!(unanswered.status, ProviderToolCallStatus::Completed);
    assert!(unanswered.pictures.is_empty());
}
