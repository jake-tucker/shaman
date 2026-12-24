//! What Codex's app-server sends for a picture a Tool Call returned, run through the adapter
//! (ADR-0088): the probe of jake-tucker/shaman#807's captures, each a live `codex app-server`'s
//! messages for one thread, with their pictures, and the texts the probe cut short, restored as
//! [`crate::pictures::captures`] says.
//!
//! Every one of the probe's fifty-five Codex captures of an app-server runs here; the one other file
//! the probe wrote for Codex, `model-side.jsonl`, is what its stand-in for the model was sent, which
//! no Client is, and is not a capture of what Codex reports.
//!
//! A cut result's text, of which the probe kept only the head, is put back holding Codex's mark as
//! the adapter matches it ([`crate::pictures::captures`]), so these captures cannot tell if Codex
//! changes its mark; that is read again from Codex's source when its pin moves.
//!
//! The captures were made on a Mac, and an `imageView` item or a generated picture names a file
//! by a path on it, which Codex's events do not hold. A test that reads one moves each such path
//! into a directory of its own, by its file name, and lays out there what the probe served, so it
//! reads the same on every platform.

use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::super::{transport::decode_notification, wire::ThreadConnectionResult};
use super::{NativeCorrelation, project_native_notification};
use crate::pictures::captures::{capture, id_of, stand_in};
use crate::protocol::{AgentSelection, AttachmentId, ModelId, PictureNotKept, ProviderId};
use crate::provider::{
    ProviderActivityId, ProviderEvent, ProviderToolCallStatus, ToolCallPictures,
};

/// Every capture of the probe's Codex app-server, which these tests run.
const CAPTURES: &[&str] = &[
    "all-tools",
    "all-tools-image-service",
    "image-generation",
    "image-generation-call-item",
    "mcp-big-picture-1mib",
    "mcp-big-picture-3mib",
    "mcp-big-picture-6mib",
    "mcp-linked-picture",
    "mcp-picture-bmp",
    "mcp-picture-gif",
    "mcp-picture-heic",
    "mcp-picture-jpeg",
    "mcp-picture-png",
    "mcp-picture-png-44kib",
    "mcp-picture-png-52kib",
    "mcp-picture-png-700kib",
    "mcp-picture-png-765kib",
    "mcp-picture-png-780kib",
    "mcp-picture-png-790kib",
    "mcp-picture-png-800kib",
    "mcp-picture-svg",
    "mcp-picture-tiff",
    "mcp-picture-webp",
    "mcp-resource-picture",
    "mcp-two-pictures",
    "raw-events-mcp-picture-png",
    "raw-events-view-image-png",
    "resume-mcp-big-picture-6mib",
    "resume-mcp-picture-png",
    "resume-mcp-picture-png-44kib",
    "resume-mcp-picture-png-52kib",
    "resume-mcp-picture-png-765kib",
    "resume-mcp-resource-picture",
    "resume-mcp-two-pictures",
    "resume-view-image-noise-6mib",
    "resume-view-image-png",
    "signed-in-image-generation",
    "signed-in-image-generation-edit",
    "signed-in-mcp-big-picture-1mib",
    "signed-in-mcp-picture-png",
    "signed-in-resume-image-generation",
    "signed-in-view-image-png",
    "view-image-absolute",
    "view-image-bmp",
    "view-image-gif",
    "view-image-heic",
    "view-image-jpeg",
    "view-image-missing",
    "view-image-noise-3mib",
    "view-image-noise-6mib",
    "view-image-noise-6mib-original",
    "view-image-png",
    "view-image-svg",
    "view-image-tiff",
    "view-image-webp",
];

/// A settled Tool Call, as the adapter reports it.
#[derive(Debug)]
struct Settled {
    name: String,
    status: ProviderToolCallStatus,
    output: String,
    output_truncated: bool,
    omitted_parts: u32,
    pictures: ToolCallPictures,
}

impl Settled {
    /// What each picture part came to, each file one names read as the Server would read it: the
    /// kind and length kept, or why not.
    fn read(&mut self) -> Vec<Result<(String, u64), PictureNotKept>> {
        self.pictures.read_files_here();
        self.pictures
            .as_read()
            .into_iter()
            .map(|read| read.map(|read| (read.mime_type, read.byte_length)))
            .collect()
    }

    /// The id of each picture part kept, each file one names read.
    fn ids(&mut self) -> Vec<AttachmentId> {
        self.pictures.read_files_here();
        self.pictures
            .as_read()
            .into_iter()
            .map(|read| read.expect("every picture part is kept").id)
            .collect()
    }
}

fn kept(kind: &str, length: u64) -> Result<(String, u64), PictureNotKept> {
    Ok((kind.to_owned(), length))
}

fn codex(name: &str) -> String {
    format!("codex/{name}")
}

/// A correlation holding the native Turn `turn` of the thread `thread` at work, as it stands once
/// `turn/start` is answered.
fn turn(thread: &str, turn: &str) -> NativeCorrelation {
    let mut correlation = NativeCorrelation::new(
        thread.to_owned(),
        ModelId::new("gpt-5.6-luna"),
        Default::default(),
        Default::default(),
    );
    correlation.begin_turn_start().expect("claim the Turn slot");
    correlation
        .finish_turn_start(
            Ok(turn.to_owned()),
            AgentSelection {
                provider: ProviderId::new("codex"),
                model: ModelId::new("gpt-5.6-luna"),
                options: Vec::new(),
            },
        )
        .expect("install the native Turn");
    correlation
}

/// The Turn a notification belongs to, where it names one.
fn turn_of(params: &Value) -> Option<(&str, &str)> {
    Some((
        params["threadId"].as_str()?,
        params["turnId"]
            .as_str()
            .or_else(|| params["turn"]["id"].as_str())?,
    ))
}

/// Every Tool Call the notifications of `events` settle, through the adapter, in the order they
/// settle: each Turn's notifications projected in a native Turn of its own, as a Session at work
/// in it would, and those before any Turn, the thread's own, passed over.
fn settled(events: &[Value]) -> Vec<Settled> {
    let mut correlation: Option<(String, NativeCorrelation)> = None;
    let mut open = HashMap::<ProviderActivityId, (String, String, bool)>::new();
    let mut settled = Vec::new();
    // A response or a request carries an id; a notification does not.
    for message in events.iter().filter(|message| message.get("id").is_none()) {
        let (Some(method), params) = (message["method"].as_str(), &message["params"]) else {
            continue;
        };
        if let Some((thread, turn_id)) = turn_of(params)
            && correlation
                .as_ref()
                .is_none_or(|(current, _)| current != turn_id)
        {
            correlation = Some((turn_id.to_owned(), turn(thread, turn_id)));
        }
        let Some((_, correlation)) = correlation.as_mut() else {
            continue;
        };
        let Some(notification) = decode_notification(method, Some(params))
            .unwrap_or_else(|error| panic!("{method} decodes: {error:?}"))
        else {
            continue;
        };
        for event in project_native_notification(correlation, notification)
            .unwrap_or_else(|error| panic!("{method} projects cleanly: {error:?}"))
        {
            match event.event {
                ProviderEvent::ToolCallStarted {
                    activity_id, name, ..
                } => {
                    open.insert(activity_id, (name, String::new(), false));
                }
                ProviderEvent::ToolCallOutputDelta {
                    activity_id,
                    content,
                } => open
                    .get_mut(&activity_id)
                    .expect("output of a started Tool Call")
                    .1
                    .push_str(&content),
                ProviderEvent::ToolCallOutputTruncated { activity_id } => {
                    open.get_mut(&activity_id)
                        .expect("output of a started Tool Call")
                        .2 = true;
                }
                ProviderEvent::ToolCallCompleted {
                    activity_id,
                    status,
                    omitted_parts,
                    pictures,
                } => {
                    let (name, output, output_truncated) =
                        open.remove(&activity_id).expect("a started Tool Call");
                    settled.push(Settled {
                        name,
                        status,
                        output,
                        output_truncated,
                        omitted_parts,
                        pictures,
                    });
                }
                _ => {}
            }
        }
    }
    settled
}

/// The one Tool Call the capture `name` settles.
fn the_tool_call(name: &str, events: &[Value]) -> Settled {
    let mut settled = settled(events);
    assert_eq!(
        settled.len(),
        1,
        "{name} settles one Tool Call: {settled:?}"
    );
    settled.remove(0)
}

/// `events` with each file an item names a picture by moved into `directory`, by its file name.
fn relocated(mut events: Vec<Value>, directory: &Path) -> Vec<Value> {
    for event in &mut events {
        for field in ["/params/item/path", "/params/item/savedPath"] {
            if let Some(Value::String(path)) = event.pointer_mut(field) {
                let name = Path::new(path.as_str())
                    .file_name()
                    .expect("a picture's path names a file")
                    .to_owned();
                *path = directory.join(name).to_string_lossy().into_owned();
            }
        }
    }
    events
}

/// The path the one `imageView` item of `events` names.
fn viewed_path(events: &[Value]) -> String {
    events
        .iter()
        .find(|event| {
            event["method"] == "item/completed" && event["params"]["item"]["type"] == "imageView"
        })
        .and_then(|event| event["params"]["item"]["path"].as_str())
        .expect("an imageView item")
        .to_owned()
}

#[test]
fn every_capture_of_codexs_app_server_is_run() {
    let directory = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/tool_call_pictures/codex"
    );
    let on_disk = std::fs::read_dir(directory)
        .expect("read the Codex captures")
        .map(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .trim_end_matches(".jsonl")
                .to_owned()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        on_disk,
        CAPTURES.iter().map(|name| (*name).to_owned()).collect(),
        "each capture beside these tests is one they run"
    );
    for name in CAPTURES {
        // Every message of every capture decodes, and every Turn projects cleanly.
        settled(&capture(&codex(name)));
    }
}

/// An MCP tool's picture is the block as the tool sent it, whatever its size up to what Codex
/// hands over whole, about 780 kB; it counts one part left out of the output.
#[test]
fn an_mcp_picture_is_kept_as_the_tool_sent_it() {
    for (name, sha256, kind, length) in [
        ("mcp-picture-png", "eebf856e", "image/png", 8290),
        ("signed-in-mcp-picture-png", "eebf856e", "image/png", 8290),
        // The raw response items Shaman does not ask for repeat the picture; none is read.
        ("raw-events-mcp-picture-png", "eebf856e", "image/png", 8290),
        ("mcp-picture-jpeg", "b0abb1fd", "image/jpeg", 1699),
        ("mcp-picture-gif", "f64169d4", "image/gif", 3143),
        ("mcp-picture-png-44kib", "96276c62", "image/png", 44_852),
        ("mcp-picture-png-52kib", "8cbe3a8d", "image/png", 53_283),
        ("mcp-picture-png-700kib", "5a02c5f2", "image/png", 715_203),
        ("mcp-picture-png-765kib", "de7e2490", "image/png", 781_113),
    ] {
        let mut settled = the_tool_call(name, &capture(&codex(name)));
        assert_eq!(
            (
                settled.status,
                settled.output.as_str(),
                settled.omitted_parts
            ),
            (ProviderToolCallStatus::Completed, "", 1),
            "{name}"
        );
        assert_eq!(settled.read(), [kept(kind, length)], "{name}");
        assert_eq!(settled.ids(), [id_of(&codex(name), sha256)], "{name}");
    }

    // The WebP the probe served was small enough to stand whole in its capture.
    let name = "mcp-picture-webp";
    let events = capture(&codex(name));
    let mut settled = the_tool_call(name, &events);
    let sent = STANDARD
        .decode(
            events
                .iter()
                .find_map(|event| {
                    event
                        .pointer("/params/item/result/content/0/data")?
                        .as_str()
                })
                .expect("the WebP's block"),
        )
        .unwrap();
    assert_eq!(settled.omitted_parts, 1);
    assert_eq!(settled.read(), [kept("image/webp", sent.len() as u64)]);
    assert_eq!(settled.ids(), [AttachmentId::of_bytes(&sent)]);
}

#[test]
fn an_mcp_results_pictures_are_its_image_blocks_and_embedded_resources_in_its_order() {
    let name = "mcp-two-pictures";
    let mut two = the_tool_call(name, &capture(&codex(name)));
    assert_eq!(two.omitted_parts, 2);
    assert!(!two.output.is_empty(), "its two text blocks are output");
    assert_eq!(
        two.read(),
        [kept("image/png", 8290), kept("image/jpeg", 1699)]
    );
    assert_eq!(
        two.ids(),
        [
            id_of(&codex(name), "eebf856e"),
            id_of(&codex(name), "b0abb1fd")
        ]
    );

    let name = "mcp-resource-picture";
    let mut resource = the_tool_call(name, &capture(&codex(name)));
    assert_eq!(resource.omitted_parts, 1);
    assert_eq!(resource.read(), [kept("image/png", 8290)]);
    assert_eq!(resource.ids(), [id_of(&codex(name), "eebf856e")]);

    let name = "mcp-linked-picture";
    let linked = the_tool_call(name, &capture(&codex(name)));
    assert_eq!(
        linked.omitted_parts, 1,
        "a resource link is a part left out"
    );
    assert!(linked.pictures.is_empty(), "and hands over no bytes");
}

/// TIFF, BMP, HEIC and SVG are counted and not kept: as an MCP tool's block, which Codex passes on
/// whatever it holds, and as a file `view_image` shows its Model, which Codex sends an item for
/// only where it could read the file, a TIFF alone of the four.
#[test]
fn tiff_bmp_heic_and_svg_are_counted_and_not_kept() {
    for name in [
        "mcp-picture-tiff",
        "mcp-picture-bmp",
        "mcp-picture-heic",
        "mcp-picture-svg",
    ] {
        let mut settled = the_tool_call(name, &capture(&codex(name)));
        assert_eq!(settled.omitted_parts, 1, "{name}");
        assert_eq!(settled.read(), [Err(PictureNotKept::NotAnImage)], "{name}");
    }

    let directory = tempfile::tempdir().unwrap();
    let name = "view-image-tiff";
    let events = relocated(capture(&codex(name)), directory.path());
    std::fs::write(
        viewed_path(&events),
        stand_in("image/tiff", 15_680, "view-image-tiff"),
    )
    .unwrap();
    let mut tiff = the_tool_call(name, &events);
    assert_eq!(tiff.omitted_parts, 1);
    assert_eq!(tiff.read(), [Err(PictureNotKept::NotAnImage)]);

    for name in ["view-image-bmp", "view-image-heic", "view-image-svg"] {
        assert!(
            settled(&capture(&codex(name))).is_empty(),
            "{name}: Codex sends no item for a file it cannot read"
        );
    }
}

/// `view_image` names an absolute path and no bytes, so the Server reads the file, once, as the
/// item completes: the item that starts it hands nothing over, and the one that completes it
/// hands over the path, which the Server reads as it keeps the Tool Call's pictures. It counts one
/// part left out, where it counted none.
#[test]
fn view_image_is_the_file_it_names_read_as_the_item_completes() {
    let directory = tempfile::tempdir().unwrap();
    for (name, kind, length) in [
        ("view-image-png", "image/png", 8290),
        ("signed-in-view-image-png", "image/png", 8290),
        ("raw-events-view-image-png", "image/png", 8290),
        // Asked for by its absolute path, outside the thread's working directory.
        ("view-image-absolute", "image/png", 8290),
        ("view-image-jpeg", "image/jpeg", 1699),
        ("view-image-gif", "image/gif", 3143),
        ("view-image-webp", "image/webp", 34),
        ("view-image-noise-3mib", "image/png", 3 * 1024 * 1024),
        ("view-image-noise-6mib", "image/png", 6 * 1024 * 1024),
        // Asked for at `detail: "original"`, which the item does not say.
        (
            "view-image-noise-6mib-original",
            "image/png",
            6 * 1024 * 1024,
        ),
    ] {
        let place = directory.path().join(name);
        std::fs::create_dir(&place).unwrap();
        let events = relocated(capture(&codex(name)), &place);
        let path = viewed_path(&events);
        let written = stand_in(kind, length, name);
        std::fs::write(&path, &written).unwrap();
        let mut settled = the_tool_call(name, &events);
        assert_eq!(settled.name, "view_image");
        assert_eq!(
            (settled.output.as_str(), settled.omitted_parts),
            ("", 1),
            "{name}"
        );
        assert_eq!(
            settled.pictures.files(),
            [Path::new(&path)],
            "{name}: the path is handed over, and nothing read yet"
        );
        assert_eq!(settled.read(), [kept(kind, length as u64)], "{name}");
        assert_eq!(settled.ids(), [AttachmentId::of_bytes(&written)], "{name}");
    }

    let name = "view-image-png";
    let mut gone = the_tool_call(name, &relocated(capture(&codex(name)), directory.path()));
    assert_eq!(
        gone.read(),
        [Err(PictureNotKept::NoFile)],
        "a file gone by the time the item completes"
    );
    assert!(
        settled(&capture(&codex("view-image-missing"))).is_empty(),
        "Codex sends no item for a file that is not there"
    );
}

/// A generated picture is the bytes in the item's `result`, and its output stays the path it was
/// saved at, the one place a reader learns where the file is. It counts one part left out, where it
/// counted none.
#[test]
fn a_generated_picture_is_decoded_from_its_result_and_its_output_stays_the_saved_path() {
    let name = "signed-in-image-generation";
    let events = capture(&codex(name));
    let saved_path = events
        .iter()
        .find_map(|event| event.pointer("/params/item/savedPath")?.as_str())
        .expect("the generation names its saved file")
        .to_owned();
    let mut generated = the_tool_call(name, &events);
    assert_eq!(generated.name, "image_gen.imagegen");
    assert_eq!(generated.status, ProviderToolCallStatus::Completed);
    assert_eq!(generated.output, saved_path);
    assert_eq!(generated.omitted_parts, 1);
    assert!(
        generated.pictures.files().is_empty(),
        "the saved file is not read where the item holds the bytes"
    );
    assert_eq!(generated.read(), [kept("image/png", 956_002)]);
    assert_eq!(generated.ids(), [id_of(&codex(name), "55112294")]);

    let name = "signed-in-image-generation-edit";
    let mut both = settled(&capture(&codex(name)))
        .into_iter()
        .filter(|settled| settled.name == "image_gen.imagegen")
        .collect::<Vec<_>>();
    assert_eq!(both.len(), 2, "a generation and its edit, a Turn apart");
    assert_eq!(both[0].read(), [kept("image/png", 989_493)]);
    assert_eq!(both[0].ids(), [id_of(&codex(name), "05ee1c78")]);
    assert_eq!(both[1].read(), [kept("image/png", 1_269_223)]);
    assert_eq!(both[1].ids(), [id_of(&codex(name), "5a4990c7")]);
}

/// With no bytes in `result`, as an item naming its picture by a `fileId` would be, the file the
/// picture was saved to is read, by `view_image`'s rule; with neither, it could not be read. Codex
/// 0.167.0 was not seen to send either, so each is the captured item with its bytes taken out.
#[test]
fn a_generated_picture_with_no_result_is_its_saved_file_and_with_neither_could_not_be_read() {
    /// The completed generation's item among `events`.
    fn generation(events: &mut [Value]) -> &mut serde_json::Map<String, Value> {
        events
            .iter_mut()
            .find(|event| {
                event["method"] == "item/completed"
                    && event["params"]["item"]["type"] == "imageGeneration"
            })
            .and_then(|event| event["params"]["item"].as_object_mut())
            .expect("the completed generation")
    }
    let name = "signed-in-image-generation";
    let directory = tempfile::tempdir().unwrap();
    let mut events = relocated(capture(&codex(name)), directory.path());
    let item = generation(&mut events);
    let bytes = STANDARD.decode(item["result"].as_str().unwrap()).unwrap();
    let saved_path = item["savedPath"].as_str().unwrap().to_owned();
    std::fs::write(&saved_path, &bytes).unwrap();

    for without in [json!(""), json!(null)] {
        let item = generation(&mut events);
        item.insert("result".to_owned(), without);
        item.insert("fileId".to_owned(), json!("file_01a22010"));
        let mut saved = the_tool_call(name, &events);
        assert_eq!(saved.output, saved_path);
        assert_eq!(saved.omitted_parts, 1);
        assert_eq!(saved.pictures.files(), [Path::new(&saved_path)]);
        assert_eq!(saved.ids(), [id_of(&codex(name), "55112294")]);
    }

    generation(&mut events).remove("savedPath");
    let mut neither = the_tool_call(name, &events);
    assert_eq!(neither.output, "");
    assert_eq!(neither.omitted_parts, 1);
    assert_eq!(neither.read(), [Err(PictureNotKept::Unreadable)]);
}

/// An MCP result past about 1 MiB arrives as one text block, the result's JSON with its middle cut
/// out, on a call marked completed. Where that text opens with an image block, the Tool Call has no
/// output and one entry, too large.
#[test]
fn a_cut_result_opening_with_an_image_block_has_no_output_and_one_entry_too_large() {
    for name in [
        "mcp-picture-png-780kib",
        "mcp-picture-png-790kib",
        "mcp-picture-png-800kib",
        "mcp-big-picture-1mib",
        "signed-in-mcp-big-picture-1mib",
        "mcp-big-picture-3mib",
        "mcp-big-picture-6mib",
    ] {
        let mut settled = the_tool_call(name, &capture(&codex(name)));
        assert_eq!(settled.status, ProviderToolCallStatus::Completed, "{name}");
        assert_eq!(settled.output, "", "{name}");
        assert!(!settled.output_truncated, "{name}");
        assert_eq!(settled.omitted_parts, 1, "{name}");
        assert_eq!(settled.read(), [Err(PictureNotKept::TooLarge)], "{name}");
    }
}

/// A cut result that does not open with an image block stays text, marked truncated. No live
/// event of the probe held one; a resumed thread's history did, the cut of a 6 MiB picture's cut
/// result, which opens with a text block, and here it completes a Turn's call as its item.
#[test]
fn a_cut_result_that_does_not_open_with_an_image_block_stays_text_marked_truncated() {
    let resumed = capture(&codex("resume-mcp-big-picture-6mib"));
    let item = resumed
        .iter()
        .find_map(|event| {
            event
                .pointer("/result/thread/turns/0/items")?
                .as_array()?
                .iter()
                .find(|item| item["type"] == "mcpToolCall")
        })
        .expect("the history holds the call")
        .clone();
    let opening = r#"{"content":[{"type":"text","text":"#;
    assert!(
        item["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with(opening)
    );
    let events = [json!({
        "method": "item/completed",
        "params": {"item": item, "threadId": "thread", "turnId": "turn", "completedAtMs": 0},
    })];
    let settled = the_tool_call("resume-mcp-big-picture-6mib", &events);
    assert_eq!(settled.status, ProviderToolCallStatus::Completed);
    assert!(settled.output.starts_with(opening));
    assert!(
        settled.output_truncated,
        "said as data, not left in the text"
    );
    assert_eq!(settled.omitted_parts, 0);
    assert!(settled.pictures.is_empty());
}

/// A resumed thread is sent each generated picture again, whole, in the answer to its resume.
/// Shaman reads that answer for the thread and its Model alone, and the resume streams no item,
/// so nothing is read again; and the picture it was sent again is the same bytes, kept by its
/// hash, so were it read it would be stored once.
#[test]
fn a_resumed_threads_generated_pictures_sent_again_are_stored_once() {
    let name = "signed-in-resume-image-generation";
    let resumed = capture(&codex(name));
    assert!(
        settled(&resumed).is_empty(),
        "the resume streams no Tool Call"
    );
    let answer = resumed
        .iter()
        .find(|message| message["result"]["thread"]["turns"].is_array())
        .expect("the answer to thread/resume")
        .clone();
    let read: ThreadConnectionResult =
        serde_json::from_value(answer["result"].clone()).expect("the answer is read");
    assert!(!read.thread.id.is_empty());

    let sent_again = answer
        .pointer("/result/thread/turns/0/items")
        .and_then(Value::as_array)
        .and_then(|items| items.iter().find(|item| item["type"] == "imageGeneration"))
        .expect("the history holds the generation whole")
        .clone();
    let events = [json!({
        "method": "item/completed",
        "params": {"item": sent_again, "threadId": "thread", "turnId": "turn", "completedAtMs": 0},
    })];
    let first = the_tool_call(
        "signed-in-image-generation",
        &capture(&codex("signed-in-image-generation")),
    )
    .ids();
    assert_eq!(
        the_tool_call(name, &events).ids(),
        first,
        "the same bytes, under the same id"
    );
    assert_eq!(first, [id_of(&codex(name), "55112294")]);
}

/// Every resume, and every turn the probe's stand-in made with no picture, settles no Tool Call
/// that returned one: a resume streams only the thread's own notifications, and Shaman reads none
/// of the turns its answer holds.
#[test]
fn a_resume_and_a_turn_with_no_picture_hand_none_over() {
    for name in [
        "resume-mcp-big-picture-6mib",
        "resume-mcp-picture-png",
        "resume-mcp-picture-png-44kib",
        "resume-mcp-picture-png-52kib",
        "resume-mcp-picture-png-765kib",
        "resume-mcp-resource-picture",
        "resume-mcp-two-pictures",
        "resume-view-image-noise-6mib",
        "resume-view-image-png",
        "all-tools",
        "all-tools-image-service",
        "image-generation",
        "image-generation-call-item",
    ] {
        assert!(
            settled(&capture(&codex(name))).is_empty(),
            "{name} settles no Tool Call"
        );
    }
}
