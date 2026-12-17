//! Pictures on the wire: what an Agent's Message says became of each picture
//! it names (ADR-0086), and what a Tool Call says became of each its result
//! returned (ADR-0088). A kept Picture's bytes are stored as an Attachment's
//! are, and a Client reads them by id over the route that hands over an
//! Attachment; nothing here carries a byte of them.

use serde::{Deserialize, Serialize};

use super::AttachmentDescriptor;

/// The most bytes one Picture may be, whatever its size in pixels: twice an
/// Attachment's, which is held to what a Provider accepts from a user
/// (ADR-0088). A Server keeps none larger, and a Client fetching one by the
/// Attachment's route reads no more.
pub const MAX_PICTURE_BYTES: usize = 10 * 1024 * 1024;

/// What became of one picture: kept, with what a Client needs to hold its
/// place before a byte arrives, or not kept, with why.
///
/// It is a Tool Call's entry whole, one for each picture part its result
/// returned, and a Message's but for how the Message named it.
///
/// It is built only as one of the two. A reader takes [`Self::kept`] first,
/// so an outcome read off the wire saying both is read as kept, and one
/// saying neither as not kept for no reason it is told.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PictureOutcome {
    /// The kept Picture, described as an Attachment is: its id, which is the
    /// hash of its bytes, its kind, its length in bytes, and its width and
    /// height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept: Option<AttachmentDescriptor>,
    /// Why nothing was kept; it stands only where nothing was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_kept: Option<PictureNotKept>,
}

impl PictureOutcome {
    /// A Picture kept, as `descriptor` describes it.
    pub fn kept(descriptor: AttachmentDescriptor) -> Self {
        Self {
            kept: Some(descriptor),
            not_kept: None,
        }
    }

    /// A picture not kept, for `reason`.
    pub fn not_kept(reason: PictureNotKept) -> Self {
        Self {
            kept: None,
            not_kept: Some(reason),
        }
    }

    /// The kept Picture, where one was kept.
    pub fn kept_picture(&self) -> Option<&AttachmentDescriptor> {
        self.kept.as_ref()
    }

    /// Why nothing was kept: never for a Picture kept, whatever an outcome
    /// read off the wire says.
    pub fn reason_not_kept(&self) -> Option<PictureNotKept> {
        self.not_kept.filter(|_| self.kept.is_none())
    }
}

/// One picture an Agent's Message names, and what became of it.
///
/// Every image a Message writes that names a file has one, kept or not; an
/// image naming none, an address on the web or another scheme's, or naming
/// no directory, has none and stays what it was written as. A link or a code
/// span has one only where its Picture was kept. A name written more than
/// one way in a Message has one, an image's where it is one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MessagePicture {
    /// The name a Client matches this by: an image's or a link's destination
    /// as a CommonMark reader hands it over, with its backslash escapes and
    /// entities resolved and the angle brackets around one taken off, or a
    /// code span's text as that reader hands it over, with the white space
    /// at its ends taken off. Not always the bytes the agent wrote.
    name: String,
    /// How the Message named it.
    named_as: PictureNaming,
    #[serde(flatten)]
    outcome: PictureOutcome,
}

impl MessagePicture {
    /// The picture `name` names, named as `named_as`, and what became of it.
    pub fn new(name: impl Into<String>, named_as: PictureNaming, outcome: PictureOutcome) -> Self {
        Self {
            name: name.into(),
            named_as,
            outcome,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn named_as(&self) -> PictureNaming {
        self.named_as
    }

    pub fn outcome(&self) -> &PictureOutcome {
        &self.outcome
    }

    /// The kept Picture, where one was kept.
    pub fn kept(&self) -> Option<&AttachmentDescriptor> {
        self.outcome.kept_picture()
    }

    /// Why nothing was kept, where nothing was and a reason was given.
    pub fn reason_not_kept(&self) -> Option<PictureNotKept> {
        self.outcome.reason_not_kept()
    }
}

/// How a Message named a picture.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PictureNaming {
    /// As a Markdown image's destination.
    Image,
    /// As a link's destination, whatever its label.
    Link,
    /// As a code span that is the file's path and nothing else.
    CodeSpan,
    /// A way this build does not know, from a side newer than it: what it
    /// names is drawn as a link's or a code span's is.
    #[serde(other)]
    Unknown,
}

/// Why a picture was not kept.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum PictureNotKept {
    /// No file stands where it names, or what stands there is not a regular
    /// file: a directory, a device or a pipe.
    NoFile,
    /// The file, or the bytes a Tool Call's result handed over, are not a
    /// PNG, JPEG, GIF or WebP image by their first bytes, whatever type was
    /// claimed for them, or their header could not be measured.
    NotAnImage,
    /// The file or the bytes are past what one Picture may be, or past what
    /// was left of what its Message or its Tool Call may keep.
    TooLarge,
    /// The file could not be read or stored; its Message's time to read its
    /// files ran out before it was; or it is one the Server does not read:
    /// in another user's home, as `~user` names it, or on another host, as a
    /// `file:` URL naming one or a network path does. For a Tool Call, the
    /// bytes its result handed over could not be decoded or stored.
    Unreadable,
    /// Its Message named, or its Tool Call returned, too many pictures before
    /// it.
    TooMany,
    /// A reason this build does not know, from a side newer than it: the
    /// picture was not kept.
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AttachmentId, AttachmentKind};

    fn descriptor() -> AttachmentDescriptor {
        AttachmentDescriptor {
            id: AttachmentId::new("abc"),
            kind: AttachmentKind::Image {
                width: 3,
                height: 2,
            },
            mime_type: "image/png".to_owned(),
            byte_length: 70,
        }
    }

    #[test]
    fn an_entry_travels_flat_and_says_one_of_two_things() {
        let kept = MessagePicture::new(
            "docs/a.png",
            PictureNaming::CodeSpan,
            PictureOutcome::kept(descriptor()),
        );
        assert_eq!(
            serde_json::to_value(&kept).unwrap(),
            serde_json::json!({
                "name": "docs/a.png",
                "named_as": "code_span",
                "kept": {
                    "id": "abc",
                    "kind": { "type": "image", "width": 3, "height": 2 },
                    "mime_type": "image/png",
                    "byte_length": 70,
                },
            })
        );
        assert_eq!(kept.kept(), Some(&descriptor()));
        assert_eq!(kept.reason_not_kept(), None);

        let missing = MessagePicture::new(
            "gone.png",
            PictureNaming::Image,
            PictureOutcome::not_kept(PictureNotKept::NoFile),
        );
        assert_eq!(
            serde_json::to_value(&missing).unwrap(),
            serde_json::json!({ "name": "gone.png", "named_as": "image", "not_kept": "no_file" })
        );
        assert_eq!(missing.kept(), None);
        assert_eq!(missing.reason_not_kept(), Some(PictureNotKept::NoFile));
    }

    #[test]
    fn a_tool_calls_entry_is_the_outcome_alone() {
        assert_eq!(
            serde_json::to_value([
                PictureOutcome::kept(descriptor()),
                PictureOutcome::not_kept(PictureNotKept::TooMany),
            ])
            .unwrap(),
            serde_json::json!([
                {
                    "kept": {
                        "id": "abc",
                        "kind": { "type": "image", "width": 3, "height": 2 },
                        "mime_type": "image/png",
                        "byte_length": 70,
                    },
                },
                { "not_kept": "too_many" },
            ])
        );
    }

    /// A Tool Call whose result returned no picture travels as one did
    /// before the list was added, and one read from a side that never sends
    /// it reads by its count alone (ADR-0088).
    #[test]
    fn a_tool_call_with_no_list_travels_and_reads_as_before() {
        let tool_call = |pictures| crate::Activity::ToolCall {
            read: None,
            id: crate::ActivityId::new(),
            turn_id: crate::TurnId::new(),
            status: crate::ActivityStatus::Completed,
            name: "screenshot".to_owned(),
            server: None,
            input: String::new(),
            input_truncated: false,
            output: String::new(),
            output_truncated: false,
            omitted_parts: 1,
            pictures,
            progress: None,
        };
        let none = tool_call(Vec::new());
        let sent = serde_json::to_value(&none).unwrap();
        assert!(sent.get("pictures").is_none(), "{sent}");
        assert_eq!(
            serde_json::from_value::<crate::Activity>(sent).unwrap(),
            none
        );

        let kept = tool_call(vec![PictureOutcome::kept(descriptor())]);
        let sent = serde_json::to_value(&kept).unwrap();
        assert_eq!(
            sent["pictures"],
            serde_json::json!([{ "kept": serde_json::to_value(descriptor()).unwrap() }])
        );
        assert_eq!(
            serde_json::from_value::<crate::Activity>(sent).unwrap(),
            kept
        );
    }

    #[test]
    fn an_entry_saying_both_reads_as_kept_and_a_newer_kind_reads_as_unknown() {
        let both: MessagePicture = serde_json::from_value(serde_json::json!({
            "name": "a.png",
            "named_as": "image",
            "kept": serde_json::to_value(descriptor()).unwrap(),
            "not_kept": "too_large",
        }))
        .unwrap();
        assert!(both.kept().is_some());
        assert_eq!(both.reason_not_kept(), None);

        let newer: MessagePicture = serde_json::from_value(serde_json::json!({
            "name": "a.png", "named_as": "html_image", "not_kept": "quarantined",
        }))
        .unwrap();
        assert_eq!(newer.named_as(), PictureNaming::Unknown);
        assert_eq!(newer.reason_not_kept(), Some(PictureNotKept::Unknown));
    }
}
