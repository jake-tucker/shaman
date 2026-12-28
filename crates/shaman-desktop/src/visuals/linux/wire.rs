//! What Shaman and its web view helper say to each other, over the helper's standard input and output.
//!
//! The helper is this same executable, so both ends are always of one build and the wire holds nothing of versions.
//! Each message is a little-endian `u32` length and that many bytes: a tag, the visual it is about, and its fields.
//! Bundles and pictures run to megabytes, so they cross as they are rather than as text.

use std::io::{self, Read, Write};
use std::sync::Arc;

use shaman_client_model::visuals::{VisualCapturedAsset, VisualDocumentBundle};

use crate::os::VisualInstanceEvent;

/// The largest message either end reads. A length past it is a stream that has lost its place.
const MAX_MESSAGE_BYTES: u32 = 512 * 1024 * 1024;

/// One mounted visual, among those a helper holds.
pub(crate) type VisualHandle = u64;

/// How a page starts, in the window's theme as it stands.
#[derive(Clone, Debug)]
pub(crate) struct PageLook {
    /// Run at the start of the document, before any script of its own.
    pub(crate) bootstrap: String,
    /// The CSS colour beneath a page that paints none of its own.
    pub(crate) background: String,
}

/// What Shaman asks of the helper.
#[derive(Clone, Debug)]
pub(crate) enum HelperRequest {
    /// Loads `bundle` in a web view of its own inside the X11 window `parent`.
    Mount {
        parent: u32,
        bundle: VisualDocumentBundle,
        look: PageLook,
    },
    Suspend(bool),
    CaptureInput(bool),
    /// Runs `update` in the document as it stands, and starts it with `look` from its next load.
    Theme {
        look: PageLook,
        update: String,
    },
    Restart {
        look: PageLook,
    },
    Snapshot {
        request_id: u64,
    },
    Close,
}

pub(crate) fn write_request(
    out: &mut impl Write,
    visual: VisualHandle,
    request: &HelperRequest,
) -> io::Result<()> {
    let mut message = Message::new(visual);
    match request {
        HelperRequest::Mount {
            parent,
            bundle,
            look,
        } => {
            message.tag(0);
            message.number(u64::from(*parent));
            message.look(look);
            message.bytes(&bundle.html);
            message.number(bundle.assets.len() as u64);
            for asset in bundle.assets.iter() {
                message.text(&asset.key);
                message.text(&asset.content_hash);
                message.text(&asset.mime_type);
                message.bytes(&asset.bytes);
            }
        }
        HelperRequest::Suspend(on) => message.switch(1, *on),
        HelperRequest::CaptureInput(on) => message.switch(2, *on),
        HelperRequest::Theme { look, update } => {
            message.tag(3);
            message.look(look);
            message.text(update);
        }
        HelperRequest::Restart { look } => {
            message.tag(4);
            message.look(look);
        }
        HelperRequest::Snapshot { request_id } => {
            message.tag(5);
            message.number(*request_id);
        }
        HelperRequest::Close => message.tag(6),
    }
    message.write(out)
}

/// Reads the next request, or `None` once Shaman has closed its end.
pub(crate) fn read_request(
    from: &mut impl Read,
) -> io::Result<Option<(VisualHandle, HelperRequest)>> {
    let Some(message) = read_message(from)? else {
        return Ok(None);
    };
    let mut fields = Fields(&message);
    let visual = fields.number()?;
    let request = match fields.tag()? {
        0 => {
            let parent = u32::try_from(fields.number()?).map_err(|_| malformed())?;
            let look = fields.look()?;
            let html = Arc::from(fields.bytes()?);
            let count = fields.number()?;
            let mut assets = Vec::new();
            for _ in 0..count {
                assets.push(VisualCapturedAsset {
                    key: fields.text()?,
                    content_hash: fields.text()?,
                    mime_type: fields.text()?,
                    bytes: Arc::from(fields.bytes()?),
                });
            }
            HelperRequest::Mount {
                parent,
                bundle: VisualDocumentBundle {
                    html,
                    assets: Arc::from(assets),
                },
                look,
            }
        }
        1 => HelperRequest::Suspend(fields.switch()?),
        2 => HelperRequest::CaptureInput(fields.switch()?),
        3 => HelperRequest::Theme {
            look: fields.look()?,
            update: fields.text()?,
        },
        4 => HelperRequest::Restart {
            look: fields.look()?,
        },
        5 => HelperRequest::Snapshot {
            request_id: fields.number()?,
        },
        6 => HelperRequest::Close,
        _ => return Err(malformed()),
    };
    fields.end()?;
    Ok(Some((visual, request)))
}

pub(crate) fn write_event(
    out: &mut impl Write,
    visual: VisualHandle,
    event: &VisualInstanceEvent,
) -> io::Result<()> {
    let mut message = Message::new(visual);
    match event {
        VisualInstanceEvent::Ready => message.tag(0),
        VisualInstanceEvent::EscapePressed => message.tag(1),
        VisualInstanceEvent::WheelDelta { dx, dy } => {
            message.tag(2);
            message.0.extend_from_slice(&dx.to_le_bytes());
            message.0.extend_from_slice(&dy.to_le_bytes());
        }
        VisualInstanceEvent::Failed(reason) => {
            message.tag(3);
            message.text(reason);
        }
        VisualInstanceEvent::Captured { request_id, result } => {
            message.tag(if result.is_ok() { 4 } else { 5 });
            message.number(*request_id);
            match result {
                Ok(png) => message.bytes(png),
                Err(reason) => message.text(reason),
            }
        }
    }
    message.write(out)
}

/// Reads the next event, or `None` once the helper has closed its end.
pub(crate) fn read_event(
    from: &mut impl Read,
) -> io::Result<Option<(VisualHandle, VisualInstanceEvent)>> {
    let Some(message) = read_message(from)? else {
        return Ok(None);
    };
    let mut fields = Fields(&message);
    let visual = fields.number()?;
    let event = match fields.tag()? {
        0 => VisualInstanceEvent::Ready,
        1 => VisualInstanceEvent::EscapePressed,
        2 => VisualInstanceEvent::WheelDelta {
            dx: fields.length()?,
            dy: fields.length()?,
        },
        3 => VisualInstanceEvent::Failed(fields.text()?),
        4 => VisualInstanceEvent::Captured {
            request_id: fields.number()?,
            result: Ok(fields.bytes()?.to_vec()),
        },
        5 => VisualInstanceEvent::Captured {
            request_id: fields.number()?,
            result: Err(fields.text()?),
        },
        _ => return Err(malformed()),
    };
    fields.end()?;
    Ok(Some((visual, event)))
}

fn malformed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "a malformed web view helper message",
    )
}

struct Message(Vec<u8>);

impl Message {
    fn new(visual: VisualHandle) -> Self {
        let mut message = Self(Vec::new());
        message.number(visual);
        message
    }

    fn tag(&mut self, tag: u8) {
        self.0.push(tag);
    }

    fn switch(&mut self, tag: u8, on: bool) {
        self.0.extend_from_slice(&[tag, u8::from(on)]);
    }

    fn number(&mut self, number: u64) {
        self.0.extend_from_slice(&number.to_le_bytes());
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.number(bytes.len() as u64);
        self.0.extend_from_slice(bytes);
    }

    fn text(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    fn look(&mut self, look: &PageLook) {
        self.text(&look.bootstrap);
        self.text(&look.background);
    }

    fn write(self, out: &mut impl Write) -> io::Result<()> {
        let length = u32::try_from(self.0.len())
            .ok()
            .filter(|length| *length <= MAX_MESSAGE_BYTES)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a web view helper message too large to send",
                )
            })?;
        out.write_all(&length.to_le_bytes())?;
        out.write_all(&self.0)?;
        out.flush()
    }
}

/// Reads one message whole, or `None` where the stream ends between two.
fn read_message(from: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut length = [0; 4];
    // A stream that ends here has ended cleanly; one that ends later was cut short.
    loop {
        match from.read(&mut length[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    from.read_exact(&mut length[1..])?;
    let length = u32::from_le_bytes(length);
    if length > MAX_MESSAGE_BYTES {
        return Err(malformed());
    }
    // Grown as it is read, so a length alone never claims the memory.
    let mut message = Vec::new();
    from.take(u64::from(length)).read_to_end(&mut message)?;
    if message.len() != length as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(message))
}

/// The fields of a message not read yet.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or_else(malformed)?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| malformed())
    }

    fn tag(&mut self) -> io::Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn switch(&mut self) -> io::Result<bool> {
        match self.tag()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(malformed()),
        }
    }

    fn number(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// A length on the screen, which is finite.
    fn length(&mut self) -> io::Result<f32> {
        Some(f32::from_le_bytes(self.array()?))
            .filter(|length| length.is_finite())
            .ok_or_else(malformed)
    }

    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let count = usize::try_from(self.number()?).map_err(|_| malformed())?;
        self.take(count)
    }

    fn text(&mut self) -> io::Result<String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| malformed())
    }

    fn look(&mut self) -> io::Result<PageLook> {
        Ok(PageLook {
            bootstrap: self.text()?,
            background: self.text()?,
        })
    }

    fn end(self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(malformed())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> VisualDocumentBundle {
        VisualDocumentBundle {
            html: Arc::from(b"<h1>\xff</h1>".to_vec()),
            assets: Arc::from(vec![VisualCapturedAsset {
                key: "assets/a.png".to_owned(),
                content_hash: "hash".to_owned(),
                mime_type: "image/png".to_owned(),
                bytes: Arc::from(vec![0, 1, 2]),
            }]),
        }
    }

    fn look() -> PageLook {
        PageLook {
            bootstrap: "start('é')".to_owned(),
            background: "#102030".to_owned(),
        }
    }

    #[test]
    fn every_request_reads_back_as_it_was_written_until_the_stream_ends() {
        let requests = [
            HelperRequest::Mount {
                parent: u32::MAX,
                bundle: bundle(),
                look: look(),
            },
            HelperRequest::Suspend(true),
            HelperRequest::Suspend(false),
            HelperRequest::CaptureInput(true),
            HelperRequest::Theme {
                look: look(),
                update: String::new(),
            },
            HelperRequest::Restart { look: look() },
            HelperRequest::Snapshot { request_id: 9 },
            HelperRequest::Close,
        ];
        let mut stream = Vec::new();
        for request in &requests {
            write_request(&mut stream, 7, request).unwrap();
        }
        let mut stream = stream.as_slice();
        for request in &requests {
            let (visual, read) = read_request(&mut stream).unwrap().unwrap();
            assert_eq!(visual, 7);
            assert_eq!(format!("{read:?}"), format!("{request:?}"));
            if let HelperRequest::Mount { bundle: read, .. } = read {
                assert_eq!(read.html, bundle().html);
                assert_eq!(read.assets[0].bytes, bundle().assets[0].bytes);
            }
        }
        assert!(read_request(&mut stream).unwrap().is_none());
    }

    #[test]
    fn every_event_reads_back_as_it_was_written() {
        for event in [
            VisualInstanceEvent::Ready,
            VisualInstanceEvent::EscapePressed,
            VisualInstanceEvent::WheelDelta { dx: -1.5, dy: 20.0 },
            VisualInstanceEvent::Failed("gone".to_owned()),
            VisualInstanceEvent::Captured {
                request_id: 3,
                result: Ok(vec![1, 2, 3]),
            },
            VisualInstanceEvent::Captured {
                request_id: 4,
                result: Err("hidden".to_owned()),
            },
        ] {
            let mut stream = Vec::new();
            write_event(&mut stream, 2, &event).unwrap();
            assert_eq!(
                read_event(&mut stream.as_slice()).unwrap(),
                Some((2, event))
            );
        }
    }

    #[test]
    fn a_message_cut_short_overlong_or_malformed_is_an_error() {
        let mut whole = Vec::new();
        write_event(&mut whole, 1, &VisualInstanceEvent::Failed("no".to_owned())).unwrap();
        for cut in 1..whole.len() {
            assert!(read_event(&mut &whole[..cut]).is_err(), "cut at {cut}");
        }
        assert!(read_event(&mut u32::MAX.to_le_bytes().as_slice()).is_err());

        let framed = |body: &[u8]| {
            let mut framed = (body.len() as u32).to_le_bytes().to_vec();
            framed.extend_from_slice(body);
            framed
        };
        let about = 1u64.to_le_bytes();
        let unknown_tag = framed(&[&about[..], &[99]].concat());
        let left_over = framed(&[&about[..], &[0, 0]].concat());
        let not_finite = framed(
            &[
                &about[..],
                &[2],
                &f32::NAN.to_le_bytes(),
                &0f32.to_le_bytes(),
            ]
            .concat(),
        );
        let long_text = framed(&[&about[..], &[3], &u64::MAX.to_le_bytes()].concat());
        for stream in [unknown_tag, left_over, not_finite, long_text] {
            assert!(read_event(&mut stream.as_slice()).is_err());
        }
    }
}
