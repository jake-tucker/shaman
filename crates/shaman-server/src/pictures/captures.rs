//! The captures of what each Provider sent for a picture a Tool Call
//! returned, from the probe of jake-tucker/shaman#807, as each adapter's tests
//! read them.
//!
//! The captures under `tests/fixtures/tool_call_pictures/` are those of
//! `docs/validation/0807-tool-call-pictures/{claude,copilot,codex}/`, taken
//! whole from commit f39390c90e20f003c5ecc904156d9f948d888123 of the
//! `probe/807-tool-call-pictures` branch: Claude Code 2.1.322 on Haiku,
//! Copilot CLI 1.0.114 on `claude-haiku-4.5`, and `codex app-server` 0.167.0
//! on `gpt-5.6-luna`, recorded on 2026-11-28. The probe replaced every long
//! base64 string with what it held: its length in characters and bytes, the
//! sha256 of the bytes and the kind they began as. [`capture`] puts bytes
//! back in each place: of that kind by their first bytes, measuring 64 by 64
//! pixels, exactly that long, and the same wherever the probe saw the same
//! bytes, so a test tells one copy from another by its id.
//!
//! The probe cut any other string past 4,000 characters to its first 400.
//! [`capture`] puts back a text as long, opening with what was kept. Where
//! that opens as an MCP result's JSON, it is a result Codex cut short for its
//! event, and is put back as [`text_for`] says. Any other text goes on with
//! filler.
//!
//! Nothing else of a capture is changed, but for the probe's own lines and
//! the marks it added to each event, which are passed over.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::protocol::AttachmentId;

/// Every event of the capture `name`, such as `claude/read-png`, as it
/// arrived, with bytes in each place the probe elided them.
pub(crate) fn capture(name: &str) -> Vec<Value> {
    let mut events = elided(name);
    events.iter_mut().for_each(restore);
    events
}

/// The id of the bytes the probe saw in the capture `name` as those whose
/// sha256 begins `sha256_prefix`, as [`capture`] restores them: what a test
/// expects a kept Picture's id to be.
pub(crate) fn id_of(name: &str, sha256_prefix: &str) -> AttachmentId {
    let mut found = None;
    for event in elided(name) {
        find_stub(&event, sha256_prefix, &mut found);
    }
    let (sniffed, bytes, sha256) =
        found.unwrap_or_else(|| panic!("{name} holds bytes whose sha256 begins {sha256_prefix}"));
    AttachmentId::of_bytes(&bytes_for(sniffed.as_deref(), bytes, &sha256))
}

/// Every event of the capture `name` as the probe committed it.
fn elided(name: &str) -> Vec<Value> {
    let path = format!(
        "{}/../../tests/fixtures/tool_call_pictures/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {path}: {error}"));
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).expect("a capture's line is JSON"))
        .filter(|line| line.get("_probe").is_none())
        .map(|mut line| {
            if let Value::Object(fields) = &mut line {
                fields.retain(|key, _| !key.starts_with('_'));
            }
            line
        })
        .collect()
}

/// Puts back bytes in every elided place of `value`, and the text in every
/// place the probe cut one short.
fn restore(value: &mut Value) {
    match value {
        Value::Object(fields) if fields.get("_elided").and_then(Value::as_str) == Some("text") => {
            let length = fields["chars"]
                .as_u64()
                .expect("a cut text says its length") as usize;
            let head = fields["head"].as_str().expect("a cut text keeps its head");
            *value = Value::String(text_for(head, length));
        }
        Value::Object(fields)
            if fields.get("_elided").and_then(Value::as_str) == Some("base64") =>
        {
            let sniffed = fields.get("sniffed").and_then(Value::as_str);
            let bytes = fields["bytes"]
                .as_u64()
                .expect("an elided string says its length") as usize;
            let sha256 = fields["sha256"]
                .as_str()
                .expect("an elided string says its hash");
            let encoded = STANDARD.encode(bytes_for(sniffed, bytes, sha256));
            let prefix = fields
                .get("data_url_prefix")
                .and_then(Value::as_str)
                .unwrap_or_default();
            *value = Value::String(format!("{prefix}{encoded}"));
        }
        Value::Object(fields) => fields.values_mut().for_each(restore),
        Value::Array(items) => items.iter_mut().for_each(restore),
        _ => {}
    }
}

fn find_stub(
    value: &Value,
    sha256_prefix: &str,
    found: &mut Option<(Option<String>, usize, String)>,
) {
    match value {
        Value::Object(fields)
            if fields.get("_elided").and_then(Value::as_str) == Some("base64") =>
        {
            let sha256 = fields["sha256"].as_str().unwrap_or_default();
            if sha256.starts_with(sha256_prefix) {
                *found = Some((
                    fields
                        .get("sniffed")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    fields["bytes"].as_u64().unwrap_or_default() as usize,
                    sha256.to_owned(),
                ));
            }
        }
        Value::Object(fields) => fields
            .values()
            .for_each(|field| find_stub(field, sha256_prefix, found)),
        Value::Array(items) => items
            .iter()
            .for_each(|item| find_stub(item, sha256_prefix, found)),
        _ => {}
    }
}

/// A text `length` characters long opening with `head`, as [the module](self)
/// says.
///
/// A head opening as an MCP result's JSON is a result Codex cut short, put
/// back as `notes-codex.md` quotes one: the kept head, filler, Codex's mark
/// where it cut the middle out, filler again, and a close that ends the
/// string the head was cut in and the result's JSON, true whichever block
/// the head opened with; the count in the mark is the text's own length, the
/// probe having kept none. The probe kept only the head, so the mark is
/// written here as the adapter matches it, and the captures cut this way
/// cannot tell if Codex changes its mark: a capture of the whole text
/// would. Read the mark again from Codex's source when its pin moves.
fn text_for(head: &str, length: usize) -> String {
    let mut text = head.to_owned();
    let left = length.saturating_sub(head.chars().count());
    if head.starts_with(r#"{"content":["#) {
        let mark = format!("…{length} chars truncated…");
        let close = r#""}],"isError":false}"#;
        let filler = left.saturating_sub(mark.chars().count() + close.len());
        text.push_str(&"A".repeat(filler / 2));
        text.push_str(&mark);
        text.push_str(&"A".repeat(filler - filler / 2));
        text.push_str(close);
        return text;
    }
    text.push_str(&".".repeat(left));
    text
}

/// Bytes `length` long beginning as the kind `kind` names, as [`capture`]
/// restores an elided picture of that kind: what a test writes to a file a
/// capture names, which Codex's events name and do not hold.
pub(crate) fn stand_in(kind: &str, length: usize, seed: &str) -> Vec<u8> {
    bytes_for(Some(kind), length, seed)
}

/// `length` bytes beginning as the kind `sniffed` names, a picture's header
/// measuring 64 by 64 where it is one, and the rest drawn from `sha256`.
fn bytes_for(sniffed: Option<&str>, length: usize, sha256: &str) -> Vec<u8> {
    let mut bytes = match sniffed {
        Some("image/png") => {
            let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
            png.extend_from_slice(&64_u32.to_be_bytes());
            png.extend_from_slice(&64_u32.to_be_bytes());
            png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
            png
        }
        Some("image/jpeg") => {
            let frame = [8, 0, 64, 0, 64, 1, 1, 0x11, 0];
            let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, (frame.len() + 2) as u8];
            jpeg.extend_from_slice(&frame);
            jpeg
        }
        Some("image/gif") => {
            let mut gif = b"GIF89a".to_vec();
            gif.extend_from_slice(&64_u16.to_le_bytes());
            gif.extend_from_slice(&64_u16.to_le_bytes());
            gif
        }
        Some("image/webp") => {
            let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
            webp.extend_from_slice(&[63, 0, 0, 63, 0, 0]);
            webp
        }
        Some("application/pdf") => b"%PDF-1.4\n".to_vec(),
        Some("image/tiff") => b"II*\0".to_vec(),
        Some("image/bmp") => b"BM".to_vec(),
        Some(other) if other.starts_with("image/") && other != "image/svg+xml" => {
            let mut iso = b"\0\0\0\x18ftyp".to_vec();
            iso.extend_from_slice(other.trim_start_matches("image/").as_bytes());
            iso
        }
        Some("image/svg+xml") => b"<svg ".to_vec(),
        _ => Vec::new(),
    };
    let seed = sha256.as_bytes();
    let mut at = 0;
    while bytes.len() < length {
        bytes.push(seed[at % seed.len()]);
        at += 1;
    }
    bytes.truncate(length.max(1));
    bytes
}

#[test]
fn every_picture_a_capture_held_is_restored_as_bytes_of_its_kind_and_length() {
    let restored = capture("claude/mcp-two-pictures");
    let result = restored
        .iter()
        .find(|line| {
            line["type"] == "user"
                && line["message"]["content"][0]["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.len() == 6)
        })
        .expect("the two pictures' result");
    let blocks = &result["message"]["content"][0]["content"];
    for (index, length, kind) in [(1, 8290, "image/png"), (4, 1699, "image/jpeg")] {
        let encoded = blocks[index]["source"]["data"].as_str().unwrap();
        let bytes = STANDARD.decode(encoded).unwrap();
        assert_eq!(bytes.len(), length);
        let descriptor = crate::attachments::describe_picture(&bytes).expect("a picture");
        assert_eq!(descriptor.mime_type, kind);
        assert_eq!(
            descriptor.kind,
            crate::protocol::AttachmentKind::Image {
                width: 64,
                height: 64
            }
        );
    }
    assert_eq!(
        id_of("claude/mcp-two-pictures", "eebf856e"),
        AttachmentId::of_bytes(
            &STANDARD
                .decode(blocks[1]["source"]["data"].as_str().unwrap())
                .unwrap()
        ),
        "the same bytes are restored the same wherever they stood"
    );
    let raw = std::fs::read_to_string(format!(
        "{}/../../tests/fixtures/tool_call_pictures/claude/mcp-two-pictures.jsonl",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    assert!(
        raw.contains("_elided"),
        "the fixture is the probe's capture as it was committed"
    );
}
